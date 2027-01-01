//! Pinned ClearML Agent installation, private configuration and supervision.
//!
//! ClearML owns queues, scheduling and task assignment. This module only
//! installs the pinned agent into a private venv, writes its private config,
//! starts/stops the foreground daemon subprocess, and exposes local
//! availability derived from consent state, policy and fresh observations.
//!
//! ClearML Agent 4.0.19's `--podman` flag only changes `--gpus` formatting; it
//! still invokes `docker`. To avoid privileged Docker while remaining native
//! rootless Podman, this module provides a private `docker` shim that execs
//! rootless Podman with a pinned container image and One-GPU CDI UUID.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::config::{ClearMlConfig, Config};
use crate::policy::{check_availability, schedule_open, Decision, LocalPolicy, Observation};
use crate::state::Store;

const CONFIG_DIR_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const EXECUTABLE_MODE: u32 = 0o700;
const LOCK_FILE: &str = "clearml-agent.lock";
const PID_FILE: &str = "clearml-agent.pid";
const LOG_FILE: &str = "clearml-agent.log";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearMlCredentials {
    pub api_server: String,
    pub web_server: String,
    pub files_server: String,
    pub access_key: String,
    pub secret_key: String,
}

impl std::fmt::Debug for ClearMlCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClearMlCredentials")
            .field("api_server", &self.api_server)
            .field("web_server", &self.web_server)
            .field("files_server", &self.files_server)
            .field("access_key", &"<redacted>")
            .field("secret_key", &"<redacted>")
            .finish()
    }
}

impl ClearMlCredentials {
    fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("api_server", &self.api_server),
            ("web_server", &self.web_server),
            ("files_server", &self.files_server),
            ("access_key", &self.access_key),
            ("secret_key", &self.secret_key),
        ] {
            if value.trim().is_empty() || value.contains(['\n', '\r', '\0']) {
                anyhow::bail!("ClearML credential field {name} is missing or invalid");
            }
        }
        for (name, value) in [
            ("api_server", &self.api_server),
            ("web_server", &self.web_server),
            ("files_server", &self.files_server),
        ] {
            if !(value.starts_with("https://") || value.starts_with("http://")) {
                anyhow::bail!("ClearML {name} must be an http(s) URL");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InstallReport {
    pub installed: bool,
    pub agent_version: String,
    pub venv_dir: PathBuf,
    pub config_path: PathBuf,
    pub config_written: bool,
    pub docker_shim: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SupervisorStatus {
    pub state: String,
    pub pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub queue: String,
    pub gpu_uuid: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Availability {
    pub available: bool,
    pub reason: String,
    pub detail: String,
    pub schedule_open: bool,
    pub local_state: String,
    pub paused: bool,
    pub draining: bool,
    pub queue: String,
    pub gpu_uuid: String,
    pub enabled: bool,
}

/// Install the pinned agent venv, private ClearML config and Podman shim.
pub fn install(cfg: &Config) -> Result<InstallReport> {
    cfg.clearml.validate()?;
    ensure_private_dir(&cfg.clearml.config_dir)?;
    ensure_private_dir(&cfg.state_dir)?;

    // ponytail: package install is network-bound and injectable via cfg paths;
    // there is no offline wheelhouse yet. Add one when a build environment
    // requires fully offline installation.
    let python = &cfg.clearml.python3;
    let marker = cfg.clearml.venv_dir.join("bin/clearml-agent");
    let installed = if marker.is_file() {
        verify_agent_version(&marker, &cfg.clearml.agent_version)?
    } else {
        let status = Command::new(python)
            .arg("-m")
            .arg("venv")
            .arg(&cfg.clearml.venv_dir)
            .status()
            .with_context(|| format!("creating ClearML venv with {}", python.display()))?;
        if !status.success() {
            anyhow::bail!(
                "python -m venv failed for {}",
                cfg.clearml.venv_dir.display()
            );
        }
        let venv_python = cfg.clearml.venv_dir.join("bin/python");
        let spec = format!("clearml-agent=={}", cfg.clearml.agent_version);
        let status = Command::new(&venv_python)
            .args(["-m", "pip", "install", "--no-cache-dir", &spec])
            .status()
            .with_context(|| format!("installing {}", spec))?;
        if !status.success() {
            anyhow::bail!("pip install {} failed", spec);
        }
        if !marker.is_file() {
            anyhow::bail!(
                "clearml-agent executable missing after install: {}",
                marker.display()
            );
        }
        true
    };

    let config_written = if cfg.clearml.agent_config.is_file() {
        false
    } else {
        let credentials = credentials_from_env()?;
        write_agent_config(cfg, &credentials)?;
        true
    };
    write_docker_shim(cfg)?;
    let _ = installed;

    Ok(InstallReport {
        installed: marker.is_file(),
        agent_version: cfg.clearml.agent_version.clone(),
        venv_dir: cfg.clearml.venv_dir.clone(),
        config_path: cfg.clearml.agent_config.clone(),
        config_written,
        docker_shim: cfg.clearml.docker_shim.clone(),
    })
}

fn verify_agent_version(agent_bin: &Path, expected: &str) -> Result<bool> {
    let out = Command::new(agent_bin)
        .arg("--version")
        .output()
        .with_context(|| format!("checking {}", agent_bin.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !text.contains(expected) {
        anyhow::bail!(
            "ClearML Agent version does not match pinned {expected}: {}",
            text.trim()
        );
    }
    Ok(true)
}

fn credentials_from_env() -> Result<ClearMlCredentials> {
    let get = |key: &str| -> Result<String> {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("{key} is required to create private clearml.conf"))
    };
    let credentials = ClearMlCredentials {
        api_server: get("CLEARML_API_SERVER")?,
        web_server: get("CLEARML_WEB_SERVER")?,
        files_server: get("CLEARML_FILES_SERVER")?,
        access_key: get("CLEARML_ACCESS_KEY")?,
        secret_key: get("CLEARML_SECRET_KEY")?,
    };
    credentials.validate()?;
    Ok(credentials)
}

/// Write private ClearML config with mode 0600. Parent directory is 0700.
pub fn write_agent_config(cfg: &Config, credentials: &ClearMlCredentials) -> Result<()> {
    credentials.validate()?;
    cfg.clearml.validate()?;
    let path = &cfg.clearml.agent_config;
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let body = render_agent_config(cfg, credentials);
    let tmp = path.with_extension(format!("conf.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE_MODE)
        .open(&tmp)
        .with_context(|| format!("creating temporary config {}", tmp.display()))?;
    file.write_all(body.as_bytes())?;
    file.sync_all()?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    Ok(())
}

fn render_agent_config(cfg: &Config, cred: &ClearMlCredentials) -> String {
    let c = &cfg.clearml;
    format!(
        r#"# Generated by Maritornes; mode 0600. Do not copy or commit.
api {{
    api_server: {api}
    web_server: {web}
    files_server: {files}
    credentials {{
        access_key: {access}
        secret_key: {secret}
    }}
}}
agent {{
    disable_task_docker_override: true
    disable_ssh_mount: true
    disable_agent_update_check: true
    docker_allow_host_environ: false
    docker_force_pull: false
    docker_apply_environment_from_vault: false
    docker_apt_cache: ""
    docker_pip_cache: ""
    docker_poetry_cache: ""
    pip_download_cache.path: ""
    vcs_cache.path: ""
    vcs_cache.enabled: false
    # The daemon creates this host dir; docker_internal_mounts maps it into
    # the container as /work/venvs so standalone execute (which otherwise
    # builds the venv in the read-only cwd) has writable scratch.
    venvs_cache.path: {venvs_host}
    docker_args_extra_precedes_task: true
    # Standalone mode skips the agent's bootstrap (which exports LOCAL_PYTHON),
    # so the execute command would run a bare "-u". The pinned image ships
    # python3 with clearml-agent preinstalled; export it before the command.
    # extra_docker_shell_script is the only hook injected in standalone mode.
    extra_docker_shell_script: ["export LOCAL_PYTHON=python3"]
    docker_internal_mounts {{
        sdk_cache: ""
        pip_download: ""
        vcs_cache: ""
        venv_build: ""
        venvs_cache: "/work/venvs"
        ssh_folder: ""
        ssh_ro_folder: ""
        apt_cache: ""
        pip_cache: ""
        poetry_cache: ""
    }}
    extra_docker_arguments: [{extra}]
    default_docker {{
        image: {image}
    }}
    docker_args_filters: ["a^"]
    # `userns` is intentionally not forbidden here: the supervisor passes
    # --userns=keep-id (rootless uid mapping for the 0600 config mount) and
    # forbidden_docker_args strips switches from extra_docker_arguments too.
    # The docker shim rejects every userns value except keep-id.
    forbidden_docker_args: ["privileged", "user", "pid", "uts", "ipc", "hostname", "env", "env-file", "entrypoint", "label", "restart", "add-host", "dns", "log-driver", "sysctl", "group-add", "runtime", "device-read", "device-write", "device-cgroup-rule"]
    protected_docker_extra_args: ["network", "ipc", "pid", "uts", "privileged", "security-opt", "userns"]
}}
sdk {{
    storage {{
        cache {{
            default_base_dir: ""
        }}
    }}
}}
"#,
        api = toml_string(&cred.api_server),
        web = toml_string(&cred.web_server),
        files = toml_string(&cred.files_server),
        access = toml_string(&cred.access_key),
        secret = toml_string(&cred.secret_key),
        image = toml_string(&c.image_ref),
        extra = render_extra_docker_args(c),
        venvs_host = toml_string(&c.venvs_host_dir().to_string_lossy()),
    )
}

fn render_extra_docker_args(c: &ClearMlConfig) -> String {
    let mut args = vec![
        "--rm".to_string(),
        "--pull=never".to_string(),
        "--device".to_string(),
        format!("nvidia.com/gpu={}", c.gpu_uuid),
        // ponytail: ClearML in-container execute must reach the API server to
        // fetch the task spec and report events, so full network isolation is
        // impossible for agent-run workloads. Rootless podman offers no egress
        // allowlist here; the default (slirp4netns) bridge is used instead and
        // the limitation is documented. Add a netavark custom network with
        // egress rules when the lab grows beyond trusted workloads.
        "--memory".to_string(),
        format!("{}m", c.max_memory_mb),
        "--pids-limit".to_string(),
        c.pids_limit.to_string(),
        "--security-opt=no-new-privileges".to_string(),
        "--cap-drop=ALL".to_string(),
        // The agent bootstrap copies the mounted config to $HOME and clones
        // code under ./code; both need a writable ephemeral dir. tmpfs keeps
        // the rootfs immutable (no --tmpfs carries to the host) while giving
        // the workload scratch space.
        "--tmpfs".to_string(),
        // Sticky world-writable so the unprivileged workload user can use
        // $HOME scratch (agent bootstrap copies the config there); podman
        // tmpfs supports no uid mapping, so mode 1777 is the mechanism.
        "/work:rw,exec,size=512m,mode=1777".to_string(),
        // Rootless podman maps host uid to container root by default; the
        // image runs as an unprivileged user that then cannot read the
        // 0600-generated ClearML config. keep-id maps the host user onto the
        // same container uid so the workload keeps its own identity.
        "--userns=keep-id".to_string(),
    ];
    if c.max_cpus > 0 {
        args.push(format!("--cpus={}", c.max_cpus));
    }
    if c.standalone && !c.code_dir.trim().is_empty() {
        // The daemon env does not cross the container boundary; without this
        // the in-container execute builds its venv ("3.11") in the read-only
        // cwd instead of using the pinned code dir.
        args.push("-e".to_string());
        args.push(format!("CLEARML_AGENT_FORCE_CODE_DIR={}", c.code_dir));
        // The workload reports its own provenance; pass the pinned revision
        // and digest so result JSON carries real values instead of "unknown".
        args.push("-e".to_string());
        args.push(format!("GIT_SHA={}", revision_of(c)));
        args.push("-e".to_string());
        args.push(format!("IMAGE_DIGEST={}", digest_of(c)));
    }
    args.iter()
        .map(|a| toml_string(a))
        .collect::<Vec<_>>()
        .join(", ")
}

fn toml_string(value: &str) -> String {
    // The renderer is only called after validation rejects control characters.
    format!("{:?}", value)
}

/// The pinned image's OCI revision label source: the repo@digest reference
/// carries no revision, so profiles must pass it via the reviewed image's
/// `org.opencontainers.image.revision` build label. Maritornes reads the
/// revision from the same label ClearML sees (`image_ref` is digest-pinned).
fn digest_of(c: &ClearMlConfig) -> String {
    // image_ref is validated as name@sha256:<64 hex>; keep only the digest part.
    match c.image_ref.rsplit_once("@sha256:") {
        Some((_, digest)) => format!("sha256:{digest}"),
        None => "unknown".to_string(),
    }
}

fn revision_of(c: &ClearMlConfig) -> String {
    // ponytail: revision lives in the image label; without a local OCI store
    // reader Maritornes takes it from the config as `code_revision` if set,
    // else "unknown" so the workload reports it honestly.
    let rev = c.code_revision.trim();
    if rev.is_empty() {
        "unknown".to_string()
    } else {
        rev.to_string()
    }
}

fn write_docker_shim(cfg: &Config) -> Result<()> {
    let shim = &cfg.clearml.docker_shim;
    let parent = shim
        .parent()
        .ok_or_else(|| anyhow::anyhow!("clearml.docker_shim has no parent directory"))?;
    ensure_private_dir(parent)?;
    let body = render_docker_shim(
        &cfg.clearml.podman_bin.to_string_lossy(),
        &cfg.state_dir.to_string_lossy(),
        &cfg.clearml.venvs_host_dir().to_string_lossy(),
        &workload_owner(cfg),
    );
    let tmp = shim.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(EXECUTABLE_MODE)
        .open(&tmp)?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(EXECUTABLE_MODE))?;
    fs::rename(&tmp, shim)?;
    fs::set_permissions(shim, fs::Permissions::from_mode(EXECUTABLE_MODE))?;
    Ok(())
}

fn render_docker_shim(
    podman: &str,
    allowed_dir: &str,
    venvs_host: &str,
    shim_owner_token: &str,
) -> String {
    let podman_json = serde_json::to_string(podman).unwrap_or_else(|_| "\"podman\"".into());
    let allowed_json = serde_json::to_string(allowed_dir).unwrap_or_else(|_| "\"\"".into());
    let venvs_host_json = serde_json::to_string(venvs_host).unwrap_or_else(|_| "\"\"".into());
    let owner_label_json = serde_json::to_string(WORKLOAD_OWNER_LABEL)
        .unwrap_or_else(|_| "\"io.maritornes.owner\"".into());
    let owner_token_json =
        serde_json::to_string(shim_owner_token).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"#!/usr/bin/python3
# Maritornes rootless Podman shim for ClearML Agent 4.0.19.
# ClearML invokes `docker`; this shim never invokes Docker.
import re, sys, os, tempfile
PODMAN = {podman_json}
ALLOWED_CONFIG_DIR = {allowed_json}
VENVS_CACHE_HOST = {venvs_host_json}
WORKLOAD_OWNER_LABEL = {owner_label_json}
WORKLOAD_OWNER_TOKEN = {owner_token_json}
ALLOWED = {{"run", "ps", "stop", "commit", "pull"}}
SECRET_RE = re.compile(r"^(?:CLEARML_ACCESS_KEY|CLEARML_SECRET_KEY|CLEARML_AUTH_TOKEN|CLEARML_AGENT_AUTH_TOKEN)=")

def fail(msg):
    sys.stderr.write("maritornes docker shim: " + msg + "\n")
    sys.exit(126)

def config_mount_source(spec):
    src = spec.rsplit(":/tmp/clearml.conf", 1)[0]
    if src.endswith(":Z") or src.endswith(":ro"):
        src = src.rsplit(":", 1)[0]
    real = os.path.realpath(src)
    root = os.path.realpath(ALLOWED_CONFIG_DIR)
    if not (real == root or real.startswith(root + os.sep)) or not os.path.isfile(real):
        fail("config mount source is not the generated ClearML config")
    return real

def venvs_mount(spec):
    # The daemon-created venvs cache (under the agent venv dir) is mapped into
    # the container as /work/venvs; it is Maritornes-owned scratch, not user
    # data. Everything else still fails closed.
    parts = spec.split(":")
    if "/work/venvs" not in parts:
        return None
    i = parts.index("/work/venvs")
    src = ":".join(parts[:i])
    real = os.path.realpath(src)
    if not (real == os.path.realpath(VENVS_CACHE_HOST) or real.startswith(os.path.realpath(VENVS_CACHE_HOST) + os.sep)) or not os.path.isdir(real):
        fail("venvs mount source is not the Maritornes venvs cache")
    return real

# ClearML Agent 4.0.19 always injects the host's ~/.git-credentials and
# ~/.gitconfig as read-only mounts when they exist; no config disables it
# (agent.disable_ssh_mount covers ~/.ssh only). The workload runs with
# --network=none, so dropping these mounts removes a pure secret leak.
GIT_CRED_MOUNT_RE = re.compile(r"^/root/\.ssh_ro\.git/(\.git-credentials|\.gitconfig)$")

def is_git_cred_mount(spec):
    dst = spec.rsplit(":", 1)[-1] if ":" in spec else ""
    return bool(GIT_CRED_MOUNT_RE.match(dst))

def sanitize_config_mount(args):
    out = []
    i = 0
    while i < len(args):
        a = args[i]
        if a in ("-v", "--volume") and i + 1 < len(args):
            spec = args[i + 1]
            if is_git_cred_mount(spec):
                i += 2
                continue
            if spec.endswith(":/tmp/clearml.conf"):
                src = config_mount_source(spec)
                # SELinux Enforcing: the temp config must carry container_file_t
                # (:Z relabels the source file) or the container cannot read it.
                out += [a, src + ":/tmp/clearml.conf:Z"]
                i += 2
                continue
            if venvs_mount(spec):
                out += [a, venvs_mount(spec) + ":/work/venvs:Z"]
                i += 2
                continue
        if a.startswith("--volume="):
            spec = a.split("=", 1)[1]
            if is_git_cred_mount(spec):
                i += 1
                continue
            if spec.endswith(":/tmp/clearml.conf"):
                src = config_mount_source(spec)
                out.append("--volume=" + src + ":/tmp/clearml.conf:Z")
                i += 1
                continue
            if venvs_mount(spec):
                out.append("--volume=" + venvs_mount(spec) + ":/work/venvs:Z")
                i += 1
                continue
        out.append(a)
        i += 1
    return out

def check_args(cmd, args):
    if cmd == "run":
        # Every workload we launch carries the deterministic ownership label so
        # stop/recovery can clean up exactly our containers and nothing else.
        # Options must precede the image positional, so prepend.
        args = ["-l", WORKLOAD_OWNER_LABEL + "=" + WORKLOAD_OWNER_TOKEN] + args
        i = 0
        while i < len(args):
            a = args[i]
            if a in ("-v", "--volume") and i + 1 < len(args):
                spec = args[i + 1]
                if is_git_cred_mount(spec):
                    i += 2
                    continue
                if not (spec.endswith(":/tmp/clearml.conf") or spec.endswith(":/tmp/clearml.conf:Z")):
                    if not venvs_mount(spec):
                        fail("host mount is not allowed: " + spec)
                    venvs_mount(spec)
                else:
                    config_mount_source(spec)
                i += 2
                continue
            if a.startswith("--volume=") and not (a.endswith(":/tmp/clearml.conf") or a.endswith(":/tmp/clearml.conf:Z")):
                if not is_git_cred_mount(a.split("=", 1)[1]):
                    fail("host mount is not allowed: " + a)
            if a == "--mount" or a.startswith("--mount="):
                fail("--mount is not allowed")
            if a in ("-e", "--env") and i + 1 < len(args) and SECRET_RE.match(args[i + 1]):
                fail("secret environment variable is not allowed")
            if a in ("--privileged", "--network=host", "--net=host", "--pid=host", "--ipc=host", "--uts=host", "--user=0", "--userns=host"):
                fail("unsafe container flag: " + a)
            if a == "--userns":
                if i + 1 >= len(args) or args[i + 1] != "keep-id":
                    fail("only --userns=keep-id is allowed")
            if a.startswith("--userns=") and a != "--userns=keep-id":
                fail("only --userns=keep-id is allowed")
            i += 1
    elif cmd in ("ps", "stop", "commit", "pull"):
        for a in args:
            if any(x in a for x in ("--privileged", "--network=host", "--mount", "--volume")):
                fail("unsafe docker option")
    else:
        fail("docker subcommand not allowed: " + cmd)

def main():
    if len(sys.argv) < 2:
        fail("missing docker subcommand")
    cmd = sys.argv[1]
    if cmd not in ALLOWED:
        fail("docker subcommand not allowed: " + cmd)
    args = sys.argv[2:]
    if cmd == "run":
        args = sanitize_config_mount(args)
    check_args(cmd, args)
    env = dict(os.environ)
    env["CLEARML_DOCKER_SKIP_GPUS_FLAG"] = "1"
    os.execvpe(PODMAN, [PODMAN, cmd] + args, env)

if __name__ == "__main__":
    main()
"#
    )
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(CONFIG_DIR_MODE))
        .with_context(|| format!("setting private permissions on {}", path.display()))?;
    Ok(())
}

/// Evaluate local availability from consent state, policy and a fresh
/// observation. Any error is propagated so callers fail closed.
pub fn availability(cfg: &Config, store: &Store) -> Result<Availability> {
    availability_at(cfg, store, Utc::now(), None)
}

fn availability_at(
    cfg: &Config,
    store: &Store,
    now: chrono::DateTime<Utc>,
    observation: Option<Observation>,
) -> Result<Availability> {
    let policy = crate::service::local_policy(cfg);
    let paused = store.paused()?;
    let draining = store.draining()?;
    let local_state = store.local_state()?;
    let obs = match observation {
        Some(o) => o,
        None => crate::service::observe(&policy, 5),
    };
    let mut decision: Decision = check_availability(&policy, paused, draining, &obs, now);
    if cfg.clearml.enabled && decision.allowed {
        if let Err(reason) = preflight_available(cfg, &obs) {
            return Ok(availability_from_decision(
                cfg,
                &policy,
                &local_state,
                paused,
                draining,
                now,
                false,
                "NOT_CONFIGURED",
                reason,
            ));
        }
    }
    if !cfg.clearml.enabled && decision.allowed {
        decision = Decision {
            allowed: false,
            reason: crate::policy::Reason::LocalPaused,
            detail: "ClearML integration is disabled in config".into(),
        };
    }
    let reason = format!("{:?}", decision.reason).to_ascii_uppercase();
    Ok(availability_from_decision(
        cfg,
        &policy,
        &local_state,
        paused,
        draining,
        now,
        decision.allowed,
        &reason,
        decision.detail,
    ))
}

#[allow(clippy::too_many_arguments)]
fn availability_from_decision(
    cfg: &Config,
    policy: &LocalPolicy,
    local_state: &str,
    paused: bool,
    draining: bool,
    now: chrono::DateTime<Utc>,
    available: bool,
    reason: &str,
    detail: String,
) -> Availability {
    Availability {
        available,
        reason: normalize_reason(reason),
        detail,
        schedule_open: schedule_open(policy, now),
        local_state: local_state.to_string(),
        paused,
        draining,
        queue: cfg.clearml.queue.clone(),
        gpu_uuid: cfg.clearml.gpu_uuid.clone(),
        enabled: cfg.clearml.enabled,
    }
}

fn normalize_reason(reason: &str) -> String {
    match reason {
        "OK" => "OK".into(),
        "LOCALPAUSED" => "LOCAL_PAUSED".into(),
        "DRAINING" => "DRAINING".into(),
        "OUTSIDEWINDOW" => "OUTSIDE_WINDOW".into(),
        "BATTERYLOW" => "BATTERY_LOW".into(),
        "MISSINGOBSERVATION" => "MISSING_OBSERVATION".into(),
        "OBSERVATIONSTALE" => "OBSERVATION_STALE".into(),
        other => other.into(),
    }
}

fn preflight_available(cfg: &Config, obs: &Observation) -> std::result::Result<(), String> {
    if !cfg.clearml.enabled {
        return Err("ClearML integration is disabled in config".into());
    }
    cfg.clearml.validate().map_err(|e| e.to_string())?;
    let agent_bin = cfg.clearml.agent_bin();
    if !agent_bin.is_file() {
        return Err(format!(
            "ClearML Agent executable missing at {}",
            agent_bin.display()
        ));
    }
    if !cfg.clearml.agent_config.is_file() {
        return Err(format!(
            "ClearML private config missing at {}",
            cfg.clearml.agent_config.display()
        ));
    }
    let mode = fs::metadata(&cfg.clearml.agent_config)
        .map_err(|e| format!("cannot stat ClearML private config: {e}"))?
        .permissions()
        .mode()
        & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "ClearML private config {} must not be accessible by group/other (mode 0600)",
            cfg.clearml.agent_config.display()
        ));
    }
    if fs::metadata(&agent_bin)
        .map(|m| m.permissions().mode() & 0o100 == 0)
        .unwrap_or(true)
    {
        return Err(format!(
            "ClearML Agent executable is not executable at {}",
            agent_bin.display()
        ));
    }
    let shim = &cfg.clearml.docker_shim;
    if !shim.is_file() {
        return Err(format!("Podman docker shim missing at {}", shim.display()));
    }
    if fs::metadata(shim)
        .map(|m| m.permissions().mode() & 0o100 == 0)
        .unwrap_or(true)
    {
        return Err(format!(
            "Podman docker shim is not executable at {}",
            shim.display()
        ));
    }
    if !cfg.clearml.podman_bin.exists() {
        return Err(format!(
            "rootless Podman executable missing at {}",
            cfg.clearml.podman_bin.display()
        ));
    }
    if cfg.clearml.max_cpus > 0 && !crate::config::cgroup_cpu_available() {
        return Err(format!(
            "clearml.max_cpus={} cannot be enforced: no cpu cgroup controller",
            cfg.clearml.max_cpus
        ));
    }
    let observed = obs
        .gpu_uuid
        .as_deref()
        .ok_or_else(|| "no GPU UUID observed".to_string())?;
    if observed != cfg.clearml.gpu_uuid {
        return Err(format!(
            "observed GPU {observed} does not match configured clearml.gpu_uuid {}",
            cfg.clearml.gpu_uuid
        ));
    }
    Ok(())
}

/// Owns one supervised `clearml-agent daemon --foreground` child process.
pub struct Supervisor {
    cfg: Config,
    child: Option<Child>,
    exit_code: Option<i32>,
    failed: bool,
}

impl Supervisor {
    /// Construct without touching network, GPU inventory or child processes.
    pub fn new(cfg: &Config) -> Result<Self> {
        cfg.clearml.validate()?;
        Ok(Self {
            cfg: cfg.clone(),
            child: None,
            exit_code: None,
            failed: false,
        })
    }

    /// Start the foreground ClearML daemon if no live instance exists.
    /// Enforces the local availability policy before touching the subprocess.
    pub fn start(&mut self) -> Result<()> {
        self.start_with_observation(None)
    }

    /// Same as [`Supervisor::start`] with an injectable observation for tests;
    /// production callers pass `None` to observe the real selected GPU.
    fn start_with_observation(&mut self, supplied: Option<Observation>) -> Result<()> {
        if self.is_running() {
            return Ok(());
        }
        // Reap a previous exited child before deciding to start again.
        let _ = self.poll()?;
        // Local policy gate: pause/drain/schedule/battery/fresh selected GPU.
        // The CLI also gates before calling start; enforcing here keeps the API
        // fail-closed for every caller.
        {
            let store = Store::open(&self.cfg.state_db())?;
            let policy = crate::service::local_policy(&self.cfg);
            let obs = supplied
                .clone()
                .unwrap_or_else(|| crate::service::observe(&policy, 5));
            let decision = check_availability(
                &policy,
                store.paused()?,
                store.draining()?,
                &obs,
                Utc::now(),
            );
            if !decision.allowed {
                anyhow::bail!(
                    "local availability policy denies ClearML Agent start: {} ({})",
                    decision.reason.as_str(),
                    decision.detail
                );
            }
        }
        verify_start_preconditions(&self.cfg)?;

        let lock_path = self.cfg.state_dir.join(LOCK_FILE);
        let lock = acquire_lock(&lock_path)?;
        // Never start a second daemon while containers from a previous dead
        // daemon still carry our ownership label. Fail closed if cleanup fails.
        cleanup_owned_containers(&self.cfg)
            .context("cleaning up orphaned ClearML workload containers before start")?;
        if let Some(pid) = read_pid(&self.cfg) {
            if pid_matches(
                &PidRecord {
                    pid,
                    starttime: None,
                    boot_id: None,
                },
                &self.cfg,
            ) && pid != self.current_pid()
            {
                anyhow::bail!("ClearML Agent already running with pid {pid}");
            }
            let _ = fs::remove_file(pid_path(&self.cfg));
        }

        let log_path = self.cfg.state_dir.join(LOG_FILE);
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(PRIVATE_FILE_MODE)
            .open(&log_path)
            .with_context(|| format!("opening {}", log_path.display()))?;
        let log_err = log.try_clone()?;

        let index = if let Some(supplied) = supplied.as_ref() {
            // Test injection: the supplied observation already passed the
            // policy UUID check above; tests do not have a real GPU inventory.
            if supplied.gpu_uuid.as_deref() != Some(self.cfg.clearml.gpu_uuid.as_str()) {
                anyhow::bail!("supplied observation does not match configured GPU UUID");
            }
            0u32
        } else {
            let gpus = crate::inventory::nvidia::list(Duration::from_secs(5));
            let selected = gpus
                .iter()
                .find(|g| g.uuid == self.cfg.clearml.gpu_uuid)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "configured clearml.gpu_uuid {} not observed; refusing to start",
                        self.cfg.clearml.gpu_uuid
                    )
                })?;
            let index = selected.index;
            if gpus.iter().filter(|g| g.index == index).count() != 1 {
                anyhow::bail!("configured GPU index {index} is ambiguous");
            }
            index
        };
        let mut cmd = Command::new(self.cfg.clearml.agent_bin());
        cmd.arg("daemon")
            .arg("--foreground")
            .arg("--podman")
            .arg("--queue")
            .arg(&self.cfg.clearml.queue)
            .arg("--gpus")
            .arg(index.to_string());
        // Standalone: the pinned image already carries the code and a
        // preinstalled clearml-agent; skip clone/pip bootstrap at runtime.
        if self.cfg.clearml.standalone {
            cmd.arg("--standalone-mode");
        }
        cmd.env_clear()
            .env("PATH", shim_path(&self.cfg))
            .env("HOME", std::env::var("HOME").unwrap_or_else(|_| "/".into()))
            .env(
                "XDG_RUNTIME_DIR",
                std::env::var("XDG_RUNTIME_DIR").unwrap_or_default(),
            )
            .env("CLEARML_CONFIG_FILE", &self.cfg.clearml.agent_config)
            .env("CLEARML_DOCKER_SKIP_GPUS_FLAG", "1")
            .env("CLEARML_AGENT_DISABLE_SSH_MOUNT", "1")
            .env("CLEARML_AGENT_DISABLE_AGENT_UPDATE_CHECK", "1")
            .env("CLEARML_AGENT_TEMP_STDOUT_FILE_DIR", &self.cfg.state_dir)
            .env("TRAINS_CONFIG_FILE", &self.cfg.clearml.agent_config);
        if self.cfg.clearml.standalone {
            cmd.env("CLEARML_AGENT_FORCE_CODE_DIR", &self.cfg.clearml.code_dir);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        // Isolate the daemon and its containers in their own process group.
        unsafe {
            cmd.pre_exec(|| {
                if libc_setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .with_context(|| format!("spawning {}", self.cfg.clearml.agent_bin().display()))?;
        let pid = child.id();
        write_pid_record(&self.cfg, pid)?;
        self.child = Some(child);
        self.exit_code = None;
        self.failed = false;
        drop(lock);
        Ok(())
    }

    /// Nonblocking reap and status poll.
    pub fn poll(&mut self) -> Result<SupervisorStatus> {
        if let Some(child) = self.child.as_mut() {
            if let Some(status) = child.try_wait().context("polling ClearML Agent child")? {
                self.exit_code = status.code();
                self.failed = !status.success();
                self.child = None;
                let _ = fs::remove_file(pid_path(&self.cfg));
                // A dead daemon can leave its container running; clean it now
                // and surface cleanup failure so callers stay fail-closed.
                cleanup_owned_containers(&self.cfg)
                    .context("cleaning up orphaned ClearML workload containers after exit")?;
            }
        }
        let live_pid = self.child.as_ref().map(|c| c.id()).or_else(|| {
            read_pid_record(&self.cfg)
                .filter(|r| pid_matches(r, &self.cfg))
                .map(|r| r.pid)
        });
        let state = if self.child.is_some() {
            "RUNNING"
        } else if self.failed {
            "FAILED"
        } else if self.exit_code.is_some() {
            "EXITED"
        } else {
            "STOPPED"
        };
        Ok(SupervisorStatus {
            state: state.into(),
            pid: live_pid,
            exit_code: self.exit_code,
            queue: self.cfg.clearml.queue.clone(),
            gpu_uuid: self.cfg.clearml.gpu_uuid.clone(),
        })
    }

    /// Stop the supervised child; SIGTERM by default, SIGKILL when forced.
    pub fn stop(&mut self, force: bool) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            terminate_pid(child.id(), force)?;
            let deadline = Instant::now() + Duration::from_secs(if force { 2 } else { 10 });
            loop {
                match child.try_wait()? {
                    Some(status) => {
                        self.exit_code = status.code();
                        self.failed = false;
                        break;
                    }
                    None if Instant::now() >= deadline => {
                        let _ = child.kill();
                        if let Ok(status) = child.wait() {
                            self.exit_code = status.code();
                        }
                        break;
                    }
                    None => std::thread::sleep(Duration::from_millis(25)),
                }
            }
        }
        let _ = fs::remove_file(pid_path(&self.cfg));
        // The daemon is gone; remove any container it left behind. Errors
        // propagate to callers (Drop ignores them).
        cleanup_owned_containers(&self.cfg)
            .context("cleaning up owned ClearML workload containers")?;
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.child.is_some()
            || read_pid_record(&self.cfg)
                .map(|r| pid_matches(&r, &self.cfg))
                .unwrap_or(false)
    }

    fn current_pid(&self) -> u32 {
        std::process::id()
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.stop(false);
    }
}

fn verify_start_preconditions(cfg: &Config) -> Result<()> {
    cfg.clearml.validate()?;
    let agent = cfg.clearml.agent_bin();
    if !agent.is_file() {
        anyhow::bail!(
            "ClearML Agent executable missing at {} (run install)",
            agent.display()
        );
    }
    let config = &cfg.clearml.agent_config;
    let meta = fs::metadata(config)
        .with_context(|| format!("ClearML private config missing at {}", config.display()))?;
    if meta.permissions().mode() & 0o077 != 0 {
        anyhow::bail!("ClearML private config must be mode 0600");
    }
    if !cfg.clearml.docker_shim.is_file() {
        anyhow::bail!(
            "rootless Podman docker shim missing at {} (run install)",
            cfg.clearml.docker_shim.display()
        );
    }
    ensure_private_dir(&cfg.state_dir)?;
    Ok(())
}

/// Label key marking containers Maritornes owns; only these are cleaned up
/// by stop/recovery so foreign containers are never touched.
pub(crate) const WORKLOAD_OWNER_LABEL: &str = "io.maritornes.owner";

/// Remove every container carrying this node's exact ownership label, using
/// the configured rootless Podman executable. Containers without the exact
/// `io.maritornes.owner=<token>` label are never queried for removal and can
/// never be removed. Returns the IDs that were removed.
///
/// Failures (podman missing, non-zero exit, malformed listing, failed rm) are
/// propagated so callers block relaunch until cleanup succeeds.
fn cleanup_owned_containers(cfg: &Config) -> Result<Vec<String>> {
    // ClearML disabled: this node supervises nothing, so no local control may
    // poke at Podman or fail on an uninstalled runtime.
    if !cfg.clearml.enabled {
        return Ok(Vec::new());
    }
    // Uninstalled runtime (no agent and no shim): nothing could have launched
    // here, so pause/stop stay usable before install (e.g. right after enroll).
    if !cfg.clearml.agent_bin().is_file() && !cfg.clearml.docker_shim.is_file() {
        return Ok(Vec::new());
    }
    let owner = workload_owner(cfg);
    let label_filter = format!("label={WORKLOAD_OWNER_LABEL}={owner}");
    let podman = &cfg.clearml.podman_bin;
    let listed = Command::new(podman)
        .args([
            "ps",
            "-a",
            "--no-trunc",
            "--filter",
            &label_filter,
            "--format",
            "{{.ID}}",
        ])
        .output()
        .with_context(|| format!("listing owned containers via {}", podman.display()))?;
    if !listed.status.success() {
        anyhow::bail!(
            "listing owned containers failed ({}): {}",
            podman.display(),
            String::from_utf8_lossy(&listed.stderr).trim()
        );
    }
    let mut ids = Vec::new();
    for line in String::from_utf8_lossy(&listed.stdout).lines() {
        let id = line.trim();
        if id.is_empty() {
            continue;
        }
        // Podman container IDs are hex; reject anything else rather than pass
        // an unexpected token to rm.
        if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            anyhow::bail!("unexpected container id from podman ps: {id:?}");
        }
        ids.push(id.to_string());
    }
    for id in &ids {
        let removed = Command::new(podman)
            .args(["rm", "--force", id])
            .output()
            .with_context(|| format!("removing owned container {id} via {}", podman.display()))?;
        if !removed.status.success() {
            anyhow::bail!(
                "removing owned container {id} failed: {}",
                String::from_utf8_lossy(&removed.stderr).trim()
            );
        }
    }
    Ok(ids)
}

/// Deterministic per-config ownership token: the pinned queue + GPU UUID +
/// image digest. Stable across daemon restarts so orphans from before a
/// restart still match. 64 lowercase hex characters.
pub(crate) fn workload_owner(cfg: &Config) -> String {
    use sha2::{Digest, Sha256};
    let material = format!(
        "{}|{}|{}",
        cfg.clearml.queue, cfg.clearml.gpu_uuid, cfg.clearml.image_ref
    );
    let digest = Sha256::digest(material.as_bytes());
    hex::encode(digest)
}

fn shim_path(cfg: &Config) -> std::ffi::OsString {
    let shim_dir = cfg
        .clearml
        .docker_shim
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let base = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![shim_dir];
    parts.extend(std::env::split_paths(&base));
    std::env::join_paths(parts).unwrap_or(base)
}

fn pid_path(cfg: &Config) -> PathBuf {
    cfg.state_dir.join(PID_FILE)
}

#[derive(Clone)]
struct PidRecord {
    pid: u32,
    starttime: Option<String>,
    boot_id: Option<String>,
}

fn boot_id() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().to_string())
}

fn proc_starttime(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let end = stat.rfind(')')?;
    let fields: Vec<&str> = stat[end + 1..].split_whitespace().collect();
    // After comm, field 3 is state; starttime is field 22 (index 19 here).
    fields.get(19).map(|s| (*s).to_string())
}

fn read_pid_record(cfg: &Config) -> Option<PidRecord> {
    let text = fs::read_to_string(pid_path(cfg)).ok()?;
    let mut parts = text.split_whitespace();
    let pid = parts.next()?.parse::<u32>().ok().filter(|p| *p > 1)?;
    let starttime = parts.next().map(str::to_string);
    let boot = parts.next().map(str::to_string);
    Some(PidRecord {
        pid,
        starttime,
        boot_id: boot,
    })
}

fn read_pid(cfg: &Config) -> Option<u32> {
    read_pid_record(cfg).map(|r| r.pid)
}

fn pid_alive(pid: u32) -> bool {
    if pid <= 1 || pid > i32::MAX as u32 {
        return false;
    }
    // A zombie child still answers kill(pid, 0); treat it as dead so external
    // stops do not wait on a process whose parent has not reaped it yet.
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(end) = stat.rfind(')') {
            if stat[end + 1..].split_whitespace().next() == Some("Z") {
                return false;
            }
        }
    }
    let rc = unsafe { libc_kill(pid as i32, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(1)
}

fn pid_matches(record: &PidRecord, cfg: &Config) -> bool {
    if !pid_alive(record.pid) {
        return false;
    }
    if let Some(expected) = record.starttime.as_deref() {
        if proc_starttime(record.pid).as_deref() != Some(expected) {
            return false;
        }
    }
    if let Some(expected) = record.boot_id.as_deref() {
        if boot_id().as_deref() != Some(expected) {
            return false;
        }
    }
    let cmdline = match fs::read(format!("/proc/{}/cmdline", record.pid)) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).replace('\0', " "),
        Err(_) => return false,
    };
    let agent = cfg.clearml.agent_bin();
    let agent_str = agent.to_string_lossy();
    cmdline.contains(agent_str.as_ref())
        || (agent_str.ends_with("clearml-agent") && cmdline.contains("clearml-agent"))
}

fn write_pid_record(cfg: &Config, pid: u32) -> Result<()> {
    let starttime = proc_starttime(pid).unwrap_or_default();
    let boot = boot_id().unwrap_or_default();
    write_private_file(
        &pid_path(cfg),
        format!("{pid} {starttime} {boot}\n").as_bytes(),
    )
}

fn terminate_pid(pid: u32, force: bool) -> Result<()> {
    if pid <= 1 || pid > i32::MAX as u32 {
        return Ok(());
    }
    let pgid = pid as i32;
    let signal = if force { 9 } else { 15 };
    // The daemon was started as a session/process-group leader. Only signal the
    // group when the group id still equals the verified pid, never an arbitrary
    // recycled process group.
    let group_rc = if unsafe { libc_getpgid(pgid) } == pgid {
        unsafe { libc_kill(-pgid, signal) }
    } else {
        -1
    };
    let pid_rc = unsafe { libc_kill(pid as i32, signal) };
    if group_rc != 0 && pid_rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(3) {
            return Err(err).with_context(|| format!("signaling ClearML Agent pid {pid}"));
        }
    }
    Ok(())
}

fn acquire_lock(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)?;
    let rc = unsafe { libc_flock(file.as_raw_fd(), 2 | 4) }; // LOCK_EX | LOCK_NB
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        anyhow::bail!("ClearML Agent lock {} busy: {err}", path.display());
    }
    Ok(file)
}

fn write_private_file(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE_MODE)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Read-only supervisor status for CLI status/services. Never creates files.
pub fn status(cfg: &Config) -> Result<SupervisorStatus> {
    let pid = read_pid_record(cfg)
        .filter(|r| pid_matches(r, cfg))
        .map(|r| r.pid);
    Ok(SupervisorStatus {
        state: if pid.is_some() { "RUNNING" } else { "STOPPED" }.into(),
        pid,
        exit_code: None,
        queue: cfg.clearml.queue.clone(),
        gpu_uuid: cfg.clearml.gpu_uuid.clone(),
    })
}

/// Stop any supervised agent from outside the owning `Supervisor` instance.
/// Idempotent: no live process returns STOPPED.
pub fn stop_running(cfg: &Config, force: bool) -> Result<SupervisorStatus> {
    if let Some(rec) = read_pid_record(cfg).filter(|r| pid_matches(r, cfg)) {
        let pid = rec.pid;
        terminate_pid(pid, force)?;
        let deadline = Instant::now() + Duration::from_secs(if force { 2 } else { 10 });
        while pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if pid_alive(pid) && pid_matches(&rec, cfg) {
            terminate_pid(pid, true)?;
        }
    }
    let _ = fs::remove_file(pid_path(cfg));
    // Clean up owned containers even when no daemon pid is live: a dead daemon
    // leaves orphaned workloads that must not survive pause/stop.
    cleanup_owned_containers(cfg).context("cleaning up owned ClearML workload containers")?;
    Ok(SupervisorStatus {
        state: "STOPPED".into(),
        pid: None,
        exit_code: None,
        queue: cfg.clearml.queue.clone(),
        gpu_uuid: cfg.clearml.gpu_uuid.clone(),
    })
}

extern "C" {
    #[link_name = "setsid"]
    fn libc_setsid() -> i32;
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
    #[link_name = "getpgid"]
    fn libc_getpgid(pid: i32) -> i32;
    #[link_name = "flock"]
    fn libc_flock(fd: i32, operation: i32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CLEARML_AGENT_VERSION;
    use crate::state::Store;
    use std::os::unix::fs::PermissionsExt;

    fn test_cfg(dir: &Path) -> Config {
        let mut cfg = Config::for_tests(dir);
        cfg.clearml.enabled = true;
        cfg.clearml.gpu_uuid = "GPU-11111111-2222-3333-4444-555555555555".into();
        cfg.clearml.queue = "gpu-test".into();
        cfg.clearml.allowed_queues = vec!["gpu-test".into()];
        cfg.clearml.venv_dir = dir.join("venv");
        cfg.clearml.agent_config = dir.join("config/clearml.conf");
        cfg.clearml.config_dir = dir.join("config");
        cfg.clearml.docker_shim = dir.join("bin/docker");
        cfg.clearml.podman_bin = dir.join("fake-podman");
        cfg.clearml.agent_bin = dir.join("fake-agent");
        cfg
    }

    fn creds() -> ClearMlCredentials {
        ClearMlCredentials {
            api_server: "https://api.example".into(),
            web_server: "https://web.example".into(),
            files_server: "https://files.example".into(),
            access_key: "access-secret".into(),
            secret_key: "super-secret".into(),
        }
    }

    fn obs(now: chrono::DateTime<Utc>) -> Observation {
        Observation {
            gpu_uuid: Some("GPU-11111111-2222-3333-4444-555555555555".into()),
            observed_at: Some(now),
            battery_percent: None,
        }
    }

    #[test]
    fn config_writer_is_private_and_contains_strict_agent_settings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        write_agent_config(&cfg, &creds()).unwrap();
        let meta = fs::metadata(&cfg.clearml.agent_config).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_meta = fs::metadata(cfg.clearml.agent_config.parent().unwrap()).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        let text = fs::read_to_string(&cfg.clearml.agent_config).unwrap();
        assert!(text.contains("disable_task_docker_override: true"));
        assert!(text.contains("docker_allow_host_environ: false"));
        assert!(text.contains("image: \"nvidia/cuda:12.6.3-cudnn-runtime-ubuntu20.04@sha256:"));
        assert!(text.contains("nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555"));
        // ClearML in-container execute needs the API server; full network
        // isolation is documented as a limitation instead.
        assert!(!text.contains("--network=none"));
        assert!(text.contains("docker_args_filters: [\"a^\"]"));
        assert!(text.contains("forbidden_docker_args: [\"privileged\", \"user\""));
        assert!(text.contains("--device"));
        assert!(text.contains("nvidia.com/gpu=GPU-11111111-2222-3333-4444-555555555555"));
        assert!(text.contains("--pids-limit"));
        assert!(!text.contains("--cpus"));
        assert!(!format!("{:?}", cfg).contains("super-secret"));
        assert!(!format!("{:?}", creds()).contains("super-secret"));
        assert!(!format!("{:?}", creds()).contains("access-secret"));
    }

    #[test]
    fn config_validation_requires_pinned_version_digest_uuid_and_queue() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        cfg.clearml.agent_version = "4.0.18".into();
        assert!(cfg.validate().is_err());
        cfg.clearml.agent_version = CLEARML_AGENT_VERSION.into();
        cfg.clearml.image_ref = "nvidia/cuda:latest".into();
        assert!(cfg.validate().is_err());
        cfg.clearml.image_ref = "nvidia/cuda@sha256:".to_string() + &"a".repeat(64);
        cfg.clearml.gpu_uuid.clear();
        assert!(cfg.validate().is_err());
        cfg.clearml.gpu_uuid = "all".into();
        assert!(cfg.validate().is_err());
        cfg.clearml.gpu_uuid = "GPU-a,GPU-b".into();
        assert!(cfg.validate().is_err());
        cfg.clearml.gpu_uuid = "GPU-x".into();
        let mid = cfg.clearml.image_ref.clone();
        cfg.clearml.image_ref = mid.replace('@', "\n@");
        assert!(cfg.validate().is_err());
        cfg.clearml.image_ref = mid;
        cfg.clearml.queue = "other".into();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn install_is_idempotent_with_fake_python_and_agent_and_preserves_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        let bin = dir.path().join("fakebin");
        fs::create_dir_all(&bin).unwrap();
        let python3 = bin.join("python3");
        fs::write(
            &python3,
            "#!/bin/sh\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"venv\" ]; then mkdir -p \"$3/bin\"; printf '#!/bin/sh\\necho CLEARML-AGENT version 4.0.19\\n' > \"$3/bin/clearml-agent\"; chmod +x \"$3/bin/clearml-agent\"; exit 0; fi\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&python3, fs::Permissions::from_mode(0o700)).unwrap();
        cfg.clearml.python3 = python3.clone();
        cfg.clearml.podman_bin = bin.join("podman");
        fs::write(&cfg.clearml.podman_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
        // Pre-create private config because install only reads credentials when absent.
        write_agent_config(&cfg, &creds()).unwrap();
        // Avoid pip: pre-create the venv marker with the pinned fake agent.
        fs::create_dir_all(cfg.clearml.venv_dir.join("bin")).unwrap();
        fs::write(
            cfg.clearml.venv_dir.join("bin/clearml-agent"),
            "#!/bin/sh\necho CLEARML-AGENT version 4.0.19\n",
        )
        .unwrap();
        fs::set_permissions(
            cfg.clearml.venv_dir.join("bin/clearml-agent"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let first = install(&cfg).unwrap();
        assert!(first.installed);
        assert!(!first.config_written);
        let mode = fs::metadata(&cfg.clearml.docker_shim)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let shim = fs::read_to_string(&cfg.clearml.docker_shim).unwrap();
        assert!(shim.contains("PODMAN ="));
        assert!(shim.contains("never invokes Docker"));
        let before = fs::read(&cfg.clearml.agent_config).unwrap();
        let second = install(&cfg).unwrap();
        assert_eq!(first, second);
        assert_eq!(fs::read(&cfg.clearml.agent_config).unwrap(), before);
    }

    #[test]
    fn availability_fails_closed_for_pause_drain_stale_missing_and_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let store = Store::open_in_memory().unwrap();
        store.set_paused(false).unwrap();
        let now = Utc::now();

        // Enabled config but uninstalled/preflight missing -> fail closed.
        let a = availability_at(&cfg, &store, now, Some(obs(now))).unwrap();
        assert!(!a.available);
        assert_eq!(a.reason, "NOT_CONFIGURED");

        // Install artifacts for happy path.
        fs::create_dir_all(cfg.clearml.venv_dir.join("bin")).unwrap();
        fs::write(
            cfg.clearml.agent_bin(),
            "#!/bin/sh\necho CLEARML-AGENT version 4.0.19\n",
        )
        .unwrap();
        fs::set_permissions(cfg.clearml.agent_bin(), fs::Permissions::from_mode(0o700)).unwrap();
        write_agent_config(&cfg, &creds()).unwrap();
        write_docker_shim(&cfg).unwrap();
        fs::write(&cfg.clearml.podman_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let ok = availability_at(&cfg, &store, now, Some(obs(now))).unwrap();
        assert!(ok.available, "{ok:?}");
        assert_eq!(ok.reason, "OK");
        assert!(ok.schedule_open);

        store.set_paused(true).unwrap();
        let a = availability_at(&cfg, &store, now, Some(obs(now))).unwrap();
        assert!(!a.available);
        assert_eq!(a.reason, "LOCAL_PAUSED");
        store.set_paused(false).unwrap();

        store.set_draining(true).unwrap();
        let a = availability_at(&cfg, &store, now, Some(obs(now))).unwrap();
        assert_eq!(a.reason, "DRAINING");
        store.set_draining(false).unwrap();

        let stale = Observation {
            observed_at: Some(now - chrono::Duration::seconds(9999)),
            ..obs(now)
        };
        let a = availability_at(&cfg, &store, now, Some(stale)).unwrap();
        assert_eq!(a.reason, "OBSERVATION_STALE");

        let missing = Observation {
            gpu_uuid: None,
            observed_at: None,
            battery_percent: None,
        };
        let a = availability_at(&cfg, &store, now, Some(missing)).unwrap();
        assert_eq!(a.reason, "MISSING_OBSERVATION");

        let mismatch = Observation {
            gpu_uuid: Some("GPU-other".into()),
            ..obs(now)
        };
        let a = availability_at(&cfg, &store, now, Some(mismatch)).unwrap();
        assert!(!a.available);
        assert_eq!(a.reason, "NOT_CONFIGURED");
    }

    #[test]
    fn supervisor_starts_fake_daemon_reaps_and_stops_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        let bin = dir.path().join("fakebin");
        fs::create_dir_all(&bin).unwrap();
        cfg.clearml.podman_bin = bin.join("podman");
        fs::write(&cfg.clearml.podman_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
        cfg.clearml.agent_config = dir.path().join("config/clearml.conf");
        write_agent_config(&cfg, &creds()).unwrap();
        fs::create_dir_all(cfg.clearml.venv_dir.join("bin")).unwrap();
        let fake_agent = cfg.clearml.venv_dir.join("bin/clearml-agent");
        fs::write(
            &fake_agent,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.args\"\nsleep 10\n",
        )
        .unwrap();
        fs::set_permissions(&fake_agent, fs::Permissions::from_mode(0o700)).unwrap();
        write_docker_shim(&cfg).unwrap();
        // Point agent_bin at a fresh empty PathBuf so agent_bin() resolves to venv.
        cfg.clearml.agent_bin = PathBuf::new();
        let store = Store::open(&cfg.state_db()).unwrap();
        store.set_paused(false).unwrap();
        let mut sup = Supervisor::new(&cfg).unwrap();
        sup.start_with_observation(Some(obs(Utc::now()))).unwrap();
        let status = sup.poll().unwrap();
        assert_eq!(status.state, "RUNNING");
        let pid = status.pid.unwrap();
        assert!(pid_alive(pid));
        // The fake agent writes its argv asynchronously; poll until it exists.
        let args_path = format!("{}.args", fake_agent.display());
        let mut args = String::new();
        for _ in 0..100 {
            if let Ok(text) = fs::read_to_string(&args_path) {
                args = text;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!args.is_empty(), "fake agent argv file never appeared");
        assert!(args.contains("--foreground"));
        assert!(args.contains("--queue"));
        assert!(args.contains("--gpus"));
        assert!(args.contains("0"));
        assert!(!args.contains("--disable-monitoring"));
        assert!(!args.contains("--standalone-mode")); // default config: not standalone
        assert!(args.lines().all(|l| l != cfg.clearml.gpu_uuid));
        let stopped = stop_running(&cfg, true).unwrap();
        assert_eq!(stopped.state, "STOPPED");
        assert!(!pid_alive(pid));
        let again = stop_running(&cfg, true).unwrap();
        assert_eq!(again.state, "STOPPED");
        // Reap child to avoid zombie and verify Supervisor::stop is idempotent.
        sup.stop(true).unwrap();
        sup.stop(true).unwrap();
    }

    #[test]
    fn positive_cpu_limit_fails_closed_without_cpu_cgroup() {
        if crate::config::cgroup_cpu_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        cfg.clearml.max_cpus = 2;
        assert!(cfg.validate().is_err());
        cfg.clearml.max_cpus = 0;
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn docker_shim_rejects_unsafe_mounts_and_execs_only_podman() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        let bin = dir.path().join("fakebin");
        fs::create_dir_all(&bin).unwrap();
        let log = dir.path().join("podman.args");
        cfg.clearml.podman_bin = bin.join("podman");
        fs::write(
            &cfg.clearml.podman_bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
        write_docker_shim(&cfg).unwrap();
        let shim = &cfg.clearml.docker_shim;
        let bad = std::process::Command::new(shim)
            .args(["run", "-v", "/home/user/.ssh:/root/.ssh", "image"])
            .output()
            .unwrap();
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("host mount"));
        let good = std::process::Command::new(shim)
            .args(["ps", "--format", "{{.ID}}"])
            .output()
            .unwrap();
        assert!(
            good.status.success(),
            "{}",
            String::from_utf8_lossy(&good.stderr)
        );
        let written = fs::read_to_string(&log).unwrap();
        assert!(written.contains("ps"));
        assert!(!written.contains("--privileged"));
        // ClearML Agent 4.0.19 injects host ~/.git-credentials mounts; the shim must strip them.
        let log2 = dir.path().join("podman2.args");
        fs::write(
            &cfg.clearml.podman_bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nexit 0\n",
                log2.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let gitcred = std::process::Command::new(shim)
            .args([
                "run",
                "-v",
                "/home/user/.git-credentials:/root/.ssh_ro.git/.git-credentials",
                "-v",
                "/home/user/.gitconfig:/root/.ssh_ro.git/.gitconfig",
                "image",
            ])
            .output()
            .unwrap();
        assert!(
            gitcred.status.success(),
            "{}",
            String::from_utf8_lossy(&gitcred.stderr)
        );
        let written2 = fs::read_to_string(&log2).unwrap();
        assert!(!written2.contains(".git-credentials"));
        assert!(!written2.contains(".gitconfig"));
    }

    #[test]
    fn recycled_pid_is_not_signaled_by_stop_running() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        // Record a different starttime so the stored PID cannot be ours.
        write_private_file(&pid_path(&cfg), format!("{pid} 1\n").as_bytes()).unwrap();
        // No owned containers exist; fake Podman answers an empty list.
        fs::write(&cfg.clearml.podman_bin, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
        let status = stop_running(&cfg, true).unwrap();
        assert_eq!(status.state, "STOPPED");
        assert!(pid_alive(pid));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn stale_pid_file_is_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        fs::write(cfg.state_dir.join(PID_FILE), "999999\n").unwrap();
        let status = status(&cfg).unwrap();
        assert_eq!(status.state, "STOPPED");
        assert_eq!(status.pid, None);
    }

    /// Fake rootless Podman: records argv, answers `ps` with two owned IDs
    /// (one full 64-hex, one short) and accepts `rm --force`.
    fn fake_owned_podman(cfg: &mut Config, log: &Path, fail_rm: bool) {
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{log}'\nif [ \"$1\" = ps ]; then\n  printf '{hex_short}\\n{hex_full}\\n'\n  exit 0\nfi\nif [ \"$1\" = rm ]; then\n  exit {rm_rc}\nfi\nexit 1\n",
            log = log.display(),
            hex_short = "deadbeefcafe",
            hex_full = "a".repeat(64),
            rm_rc = if fail_rm { 1 } else { 0 },
        );
        fs::write(&cfg.clearml.podman_bin, script).unwrap();
        fs::set_permissions(&cfg.clearml.podman_bin, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn stop_running_removes_only_exact_owned_label_containers_and_recovers_without_pid() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        let log = dir.path().join("podman.args");
        fake_owned_podman(&mut cfg, &log, false);
        // Installed runtime markers: agent binary + docker shim present.
        fs::write(cfg.clearml.agent_bin(), "#!/bin/sh\nexit 0\n").unwrap();
        fs::create_dir_all(cfg.clearml.docker_shim.parent().unwrap()).unwrap();
        fs::write(&cfg.clearml.docker_shim, "#!/bin/sh\nexit 0\n").unwrap();
        // Dead/stale pidfile: daemon crashed leaving container behind.
        fs::write(cfg.state_dir.join(PID_FILE), "999999\n").unwrap();
        let owner = workload_owner(&cfg);
        assert_eq!(owner.len(), 64);
        assert!(owner
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        let status = stop_running(&cfg, false).unwrap();
        assert_eq!(status.state, "STOPPED");
        let calls = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(lines[0], "ps");
        assert!(lines.contains(&"-a"));
        assert!(lines.contains(&"--no-trunc"));
        assert!(lines.contains(&"--filter"));
        let want_filter = format!("label={WORKLOAD_OWNER_LABEL}={owner}");
        assert!(lines.contains(&want_filter.as_str()), "{lines:?}");
        // rm --force called once per listed owned ID, never with --all.
        let rm_calls: Vec<&str> = lines.iter().copied().filter(|l| *l == "rm").collect();
        assert_eq!(rm_calls.len(), 2, "{lines:?}");
        assert!(!lines.contains(&"--all"));
        assert!(lines.contains(&"deadbeefcafe"));
        assert!(lines.contains(&"a".repeat(64).as_str()));
        // Only listed owned IDs were passed to rm; never another container.
        let rm_positions: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| **l == "rm")
            .map(|(i, _)| i)
            .collect();
        for pos in rm_positions {
            assert_eq!(lines[pos + 1], "--force");
            assert!(lines[pos + 2] == "deadbeefcafe" || lines[pos + 2] == "a".repeat(64));
        }
    }

    #[test]
    fn start_blocks_when_orphan_cleanup_fails_and_succeeds_after() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        let log = dir.path().join("podman.args");
        write_agent_config(&cfg, &creds()).unwrap();
        write_docker_shim(&cfg).unwrap();
        fs::create_dir_all(cfg.clearml.venv_dir.join("bin")).unwrap();
        let fake_agent = cfg.clearml.venv_dir.join("bin/clearml-agent");
        fs::write(&fake_agent, "#!/bin/sh\nsleep 10\n").unwrap();
        fs::set_permissions(&fake_agent, fs::Permissions::from_mode(0o700)).unwrap();
        cfg.clearml.agent_bin = PathBuf::new();
        let store = Store::open(&cfg.state_db()).unwrap();
        store.set_paused(false).unwrap();
        // Podman fails to remove the orphan: relaunch must be refused.
        fake_owned_podman(&mut cfg, &log, true);
        let mut sup = Supervisor::new(&cfg).unwrap();
        let err = sup
            .start_with_observation(Some(obs(Utc::now())))
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("orphaned ClearML workload containers"),
            "{err:#}"
        );
        assert!(!pid_path(&cfg).exists());
        // Cleanup now succeeds: start proceeds.
        fake_owned_podman(&mut cfg, &log, false);
        sup.start_with_observation(Some(obs(Utc::now()))).unwrap();
        let st = sup.poll().unwrap();
        assert_eq!(st.state, "RUNNING");
        sup.stop(true).unwrap();
        assert!(!pid_alive(st.pid.unwrap()));
    }

    #[test]
    fn cleanup_is_skipped_when_clearml_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = test_cfg(dir.path());
        cfg.clearml.enabled = false;
        cfg.clearml.podman_bin = dir.path().join("does-not-exist");
        let status = stop_running(&cfg, false).unwrap();
        assert_eq!(status.state, "STOPPED");
        assert!(cleanup_owned_containers(&cfg).unwrap().is_empty());
    }
}

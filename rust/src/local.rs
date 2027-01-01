//! Local control: pause/resume, drain, stop-now, uninstall, control socket.
//!
//! All operations work offline against the local store and the managed ClearML
//! Agent subprocess. `pause` prevails over every server-side instruction and
//! stops the supervised agent; `resume` only clears the local pause.

use anyhow::{Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::clearml_agent;
use crate::config::Config;
use crate::state::Store;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ControlResult {
    pub state: String,
    pub paused: bool,
    pub draining: bool,
    pub supervisor: clearml_agent::SupervisorStatus,
}

fn result(store: &Store, cfg: &Config) -> Result<ControlResult> {
    Ok(ControlResult {
        state: store.local_state()?,
        paused: store.paused()?,
        draining: store.draining()?,
        supervisor: clearml_agent::status(cfg)?,
    })
}

/// Pause the node and stop the supervised ClearML Agent subprocess.
pub fn pause(store: &Store, cfg: &Config) -> Result<ControlResult> {
    store.set_paused(true)?;
    store.set_local_state("PAUSED")?;
    clearml_agent::stop_running(cfg, false)?;
    result(store, cfg)
}

/// Resume only when not draining.
pub fn resume(store: &Store, cfg: &Config) -> Result<ControlResult> {
    store.set_paused(false)?;
    if !store.draining()? {
        store.set_local_state("AVAILABLE")?;
    }
    result(store, cfg)
}

/// Drain: stop accepting new work and stop the supervised agent.
pub fn drain(store: &Store, cfg: &Config) -> Result<ControlResult> {
    store.set_draining(true)?;
    store.set_local_state("DRAINING")?;
    clearml_agent::stop_running(cfg, false)?;
    result(store, cfg)
}

/// Cancel a drain (undo).
pub fn undrain(store: &Store, cfg: &Config) -> Result<ControlResult> {
    store.set_draining(false)?;
    if !store.paused()? {
        store.set_local_state("AVAILABLE")?;
    }
    result(store, cfg)
}

/// Stop the supervised ClearML Agent now (force) and pause the node.
///
/// ClearML owns job state; once ClearML Agent has reported a stopped child as
/// aborted/failed, the stopped process is only cleared here (no fake finish).
pub fn stop_now(store: &Store, cfg: &Config) -> Result<ControlResult> {
    store.set_paused(true)?;
    store.set_local_state("PAUSED")?;
    clearml_agent::stop_running(cfg, true)?;
    result(store, cfg)
}

/// What uninstall removes. Never deletes user data directories by default.
#[derive(Debug, Clone, PartialEq)]
pub struct UninstallPlan {
    pub remove: Vec<String>,
    pub keep: Vec<String>,
}

/// Uninstall is explicit and prints what it will remove before doing it.
pub fn uninstall_plan(state_dir: &std::path::Path) -> UninstallPlan {
    UninstallPlan {
        remove: vec![format!(
            "{} (agent state and identity files)",
            state_dir.display()
        )],
        keep: vec![
            "ventero/server data (on the server)".into(),
            "ClearML Agent venv/config, user service and binary".into(),
        ],
    }
}

/// Execute uninstall: stop the supervised agent, then remove only known owned
/// files (state.db + SQLite sidecars, identity dir, control socket, pid/log) of
/// a verified Maritornes state dir. Other user files in `state_dir` are kept.
pub fn uninstall(
    store_dir: &std::path::Path,
    cfg: &Config,
    confirm: bool,
) -> Result<UninstallPlan> {
    let plan = uninstall_plan(store_dir);
    if confirm {
        clearml_agent::stop_running(cfg, true)?;
        // Verify this really looks like our state dir before deleting anything.
        let owned_indicator = store_dir.join("state.db").is_file()
            || store_dir.join("identity").is_dir()
            || store_dir.join("control.sock").exists();
        if store_dir.exists() && owned_indicator {
            for name in [
                "state.db",
                "state.db-wal",
                "state.db-shm",
                "control.sock",
                "clearml-agent.pid",
                "clearml-agent.lock",
                "clearml-agent.log",
            ] {
                let path = store_dir.join(name);
                if path.is_file() || path.is_symlink() {
                    std::fs::remove_file(&path)?;
                }
            }
            let identity = store_dir.join("identity");
            if identity.is_dir() && !identity.is_symlink() {
                for name in ["key.pem", "node.crt", "node.csr", "ca.crt"] {
                    let path = identity.join(name);
                    if path.is_file() || path.is_symlink() {
                        std::fs::remove_file(path)?;
                    }
                }
                if std::fs::read_dir(&identity)?.next().is_none() {
                    std::fs::remove_dir(identity)?;
                }
            }
        }
    }
    Ok(plan)
}

/// Local control socket (spec §2): owner-only Unix socket, one JSON line per
/// command, answered with one JSON line. Commands: status, pause, resume,
/// drain, undrain, stop-now. No shell strings are accepted.
pub fn serve_control_socket(socket_path: &Path, cfg: &Config) -> Result<()> {
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding local control socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    let owned = cfg.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => continue,
            });
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let cmd = line.trim();
            let store = match Store::open(&owned.state_db()) {
                Ok(s) => s,
                Err(e) => {
                    let _ = writeln!(stream, "{{\"ok\":false,\"error\":\"{e}\"}}");
                    continue;
                }
            };
            let out = match cmd {
                "pause" => pause(&store, &owned).map(|r| serde_json::json!(r)),
                "resume" => resume(&store, &owned).map(|r| serde_json::json!(r)),
                "drain" => drain(&store, &owned).map(|r| serde_json::json!(r)),
                "undrain" => undrain(&store, &owned).map(|r| serde_json::json!(r)),
                "stop-now" => stop_now(&store, &owned).map(|r| serde_json::json!(r)),
                "status" => result(&store, &owned).map(|r| serde_json::json!(r)),
                _ => Err(anyhow::anyhow!("unknown control command")),
            };
            let payload = match out {
                Ok(v) => serde_json::json!({ "ok": true, "result": v }),
                Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }),
            };
            let _ = writeln!(stream, "{payload}");
        }
    });
    Ok(())
}

/// Convenience path used by the service loop: `<state_dir>/control.sock`.
pub fn default_socket_path(state_dir: &Path) -> PathBuf {
    state_dir.join("control.sock")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    #[test]
    fn uninstall_keeps_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_tests(dir.path());
        Store::open(&cfg.state_db()).unwrap();
        std::fs::create_dir(cfg.identity_dir()).unwrap();
        let other = cfg.identity_dir().join("notes");
        std::fs::write(&other, "retain").unwrap();
        uninstall(dir.path(), &cfg, true).unwrap();
        assert_eq!(std::fs::read_to_string(other).unwrap(), "retain");
        assert!(!cfg.state_db().exists());
    }

    #[test]
    fn control_socket_answers_json_and_rejects_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let cfg: Config = toml::from_str(&format!(
            "server_url = \"http://localhost\"\nnode_name = \"test\"\nstate_dir = \"{}\"\n[clearml]\nenabled = false\n",
            dir.path().display()
        ))
        .unwrap();
        let sock = dir.path().join("control.sock");
        {
            let _store = Store::open(&cfg.state_db()).unwrap();
        }
        serve_control_socket(&sock, &cfg).unwrap();
        let mut stream = UnixStream::connect(&sock).unwrap();
        stream.write_all(b"pause\n").unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(line.contains("\"ok\":true"), "{line}");

        let mut stream2 = UnixStream::connect(&sock).unwrap();
        stream2.write_all(b"rm -rf /\n").unwrap();
        let mut reader2 = BufReader::new(stream2.try_clone().unwrap());
        line.clear();
        reader2.read_line(&mut line).unwrap();
        assert!(line.contains("\"ok\":false"), "{line}");
    }
}

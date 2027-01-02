//! Command line interface (clap derive).
//!
//! Subcommands: `enroll`, `rotate-key`, `install`, `availability`, `status`,
//! `doctor`, `pause`, `resume`, `drain`, `stop --now`, `privacy`, `uninstall`,
//! `once`, `run`. ClearML is the only scheduler/executor; the CLI only installs and
//! supervises its agent, reports inventory/heartbeat and serves local control.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::clearml_agent;
use crate::config::Config;
use crate::identity::Identity;
use crate::local;
use crate::service;
use crate::state::Store;
use crate::transport::{Transport, TransportConfig};

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn on_shutdown_signal(_signal: i32) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

/// Install SIGINT/SIGTERM/SIGHUP handlers so the run loop exits cleanly and
/// `Supervisor`'s Drop stops the ClearML Agent subprocess (no orphan).
fn install_shutdown_handlers() {
    let handler = on_shutdown_signal as usize;
    for sig in [1, 2, 15] {
        // SAFETY: handler only stores to an atomic, async-signal-safe.
        unsafe {
            signal(sig, handler);
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "maritornes",
    version,
    about = "Community GPU node agent (supervises ClearML Agent, respects local consent)"
)]
pub struct Cli {
    /// Path to config.toml (default ~/.config/maritornes/config.toml)
    #[arg(long, global = true)]
    pub config: Option<std::path::PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Enroll this node with Ventero (key fingerprint, approval, signed activation)
    Enroll {
        /// Wait for admin approval (seconds)
        #[arg(long, default_value_t = 600)]
        wait: u64,
        /// Hostname reported to Ventero at enrollment
        #[arg(long)]
        hostname: Option<String>,
    },
    /// Rotate the node signing key (signed with the old key, 7-day server overlap)
    RotateKey,
    /// Install/verify the pinned ClearML Agent venv and private config
    Install {
        #[arg(long)]
        json: bool,
    },
    /// Show local availability (pause, drain, schedule, battery, GPU observation)
    Availability {
        #[arg(long)]
        json: bool,
    },
    /// Print local node status
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Check local prerequisites (podman rootless, CDI, driver, SELinux, disk)
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Pause the node and stop the supervised ClearML Agent (prevails over Ventero)
    Pause,
    /// Resume the node (unless draining)
    Resume,
    /// Drain: stop accepting new work and stop the supervised agent
    Drain {
        /// Cancel the drain
        #[arg(long)]
        undo: bool,
    },
    /// Stop the supervised ClearML Agent now (local control)
    Stop {
        /// Required: confirms immediate local stop
        #[arg(long, required = true)]
        now: bool,
    },
    /// Print what leaves the machine and how to delete local data
    Privacy {
        #[arg(long)]
        json: bool,
    },
    /// Print uninstall plan; `--confirm` stops the agent and deletes local state
    Uninstall {
        #[arg(long)]
        confirm: bool,
    },
    /// One supervision cycle (heartbeat, inventory, availability) and exit
    Once {
        #[arg(long)]
        json: bool,
    },
    /// Supervise ClearML Agent until stopped (heartbeat, inventory, control)
    Run {
        /// Seconds between heartbeat/supervision cycles
        #[arg(long, default_value_t = 10)]
        interval: u64,
        /// Run exactly one cycle
        #[arg(long)]
        once: bool,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    let path = cli.config.unwrap_or_else(Config::default_path);
    // Commands that can run without an existing config (doctor/privacy).
    match &cli.command {
        Command::Doctor { json } => {
            let selected = Config::load(&path)
                .ok()
                .and_then(|cfg| Some(cfg.clearml.gpu_uuid).filter(|u| !u.is_empty()));
            let report = service::doctor_with_inventory(selected.as_deref(), 5);
            print_doctor(&report, *json);
            return Ok(());
        }
        Command::Privacy { json } => {
            print_privacy(*json);
            return Ok(());
        }
        _ => {}
    }

    let cfg = Config::load(&path).with_context(|| {
        format!(
            "loading config from {} (see README to create it)",
            path.display()
        )
    })?;
    let store = Store::open(&cfg.state_db())?;
    let identity = Identity::new(&cfg.identity_dir());

    match cli.command {
        Command::Enroll { wait, hostname } => {
            let host = hostname.unwrap_or_else(hostname_default);
            let transport = Transport::anonymous(TransportConfig::new(cfg.server_url.clone()))?;
            let started = service::enroll_start(&transport, &cfg, &identity, &host, 1)?;
            let code = started
                .get("enroll_code")
                .or_else(|| started.get("code"))
                .and_then(|v| v.as_str())
                .context("server did not return an enrollment code")?;
            if let Some(url) = started.get("verify_url").and_then(|v| v.as_str()) {
                println!("Approve this node at {url}");
            }
            println!("Enrollment code: {code} (expires in 10 minutes)");
            let fp = service::enroll_wait_and_activate(&cfg.server_url, &identity, code, wait)?;
            // Newly enrolled nodes stay paused until local doctor + consent.
            store.set_paused(true)?;
            store.set_local_state("PAUSED")?;
            println!("Enrolled. Key fingerprint: {fp}");
            println!("Node is locally paused; run `maritornes doctor`, then `maritornes resume`.");
            Ok(())
        }
        Command::RotateKey => {
            let transport = service::node_transport(&cfg, &identity)?;
            let rotated = service::rotate_key(&transport, &identity)?;
            println!(
                "Rotated key: old={} new={}",
                Identity::short_fp(&rotated.old_fingerprint),
                Identity::short_fp(&rotated.new_fingerprint)
            );
            println!(
                "Old credential remains valid server-side for the 7-day overlap, then revoked."
            );
            Ok(())
        }
        Command::Install { json } => {
            let report = clearml_agent::install(&cfg)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "installed={} version={} venv={} config={} shim={}",
                    report.installed,
                    report.agent_version,
                    report.venv_dir.display(),
                    report.config_path.display(),
                    report.docker_shim.display()
                );
            }
            Ok(())
        }
        Command::Availability { json } => {
            let avail = clearml_agent::availability(&cfg, &store)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&avail)?);
            } else if avail.available {
                println!("available ({})", avail.reason);
            } else {
                println!("unavailable ({}): {}", avail.reason, avail.detail);
            }
            Ok(())
        }
        Command::Status { json } => {
            let status = service::status(&cfg, &store, &identity)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "{} v{} state={} paused={} draining={} agent={} queue={} gpu={} key={}",
                    status.node_name,
                    status.version,
                    status.local_state,
                    status.paused,
                    status.draining,
                    status.supervisor.state,
                    status.supervisor.queue,
                    status.supervisor.gpu_uuid,
                    status.key_fingerprint,
                );
            }
            Ok(())
        }
        Command::Doctor { .. } => unreachable!(),
        Command::Pause => {
            let res = local::pause(&store, &cfg)?;
            print_control(&res);
            Ok(())
        }
        Command::Resume => {
            let res = local::resume(&store, &cfg)?;
            print_control(&res);
            Ok(())
        }
        Command::Drain { undo } => {
            let res = if undo {
                local::undrain(&store, &cfg)?
            } else {
                local::drain(&store, &cfg)?
            };
            print_control(&res);
            Ok(())
        }
        Command::Stop { now } => {
            if !now {
                anyhow::bail!("`maritornes stop` requires --now (immediate local stop)");
            }
            let res = local::stop_now(&store, &cfg)?;
            print_control(&res);
            Ok(())
        }
        Command::Privacy { json } => {
            print_privacy(json);
            Ok(())
        }
        Command::Uninstall { confirm } => {
            let plan = local::uninstall(&cfg.state_dir, &cfg, confirm)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "remove": plan.remove, "keep": plan.keep, "deleted": confirm
                }))?
            );
            Ok(())
        }
        Command::Run { interval, once } => {
            let transport = service::node_transport(&cfg, &identity)?;
            // Serve pause/resume/drain/stop-now over the owner-only Unix socket.
            let socket = local::default_socket_path(&cfg.state_dir);
            if let Err(e) = local::serve_control_socket(&socket, &cfg) {
                tracing::warn!("local control socket unavailable: {e}");
            }
            SHUTDOWN.store(false, Ordering::SeqCst);
            install_shutdown_handlers();
            let mut supervisor = clearml_agent::Supervisor::new(&cfg)?;
            loop {
                if SHUTDOWN.load(Ordering::SeqCst) {
                    tracing::info!("shutdown signal received; stopping ClearML Agent");
                    supervisor.stop(false)?;
                    break;
                }
                let revoked = match service::heartbeat(&transport, &store, &cfg, 5) {
                    Ok(()) => {
                        store.set_meta("revoked", "0")?;
                        false
                    }
                    Err(e) => {
                        let is_revoked = service::is_revoked(&e);
                        tracing::warn!(revoked = is_revoked, "heartbeat failed: {e}");
                        if is_revoked {
                            store.set_meta("revoked", "1")?;
                        }
                        store.get_meta("revoked")?.as_deref() == Some("1")
                    }
                };
                if let Err(e) = service::push_inventory(&transport, &store, 5) {
                    tracing::warn!("inventory push failed: {e}");
                }
                if revoked {
                    tracing::warn!(
                        "node eligibility revoked by Ventero (403); stopping ClearML Agent"
                    );
                    supervisor.stop(true)?;
                } else {
                    match clearml_agent::availability(&cfg, &store) {
                        Ok(av) if av.available => {
                            if let Err(e) = supervisor.start() {
                                tracing::warn!("clearML agent start refused: {e}");
                            }
                        }
                        Ok(av) => {
                            tracing::info!(reason = %av.reason, detail = %av.detail, "node unavailable; ensuring ClearML Agent stopped");
                            supervisor.stop(false)?;
                        }
                        Err(e) => {
                            tracing::warn!("availability check failed (fail closed): {e}");
                            supervisor.stop(false)?;
                        }
                    }
                }
                match supervisor.poll() {
                    Ok(st) => tracing::debug!(state = %st.state, pid = ?st.pid, "supervisor poll"),
                    Err(e) => tracing::warn!("supervisor poll failed: {e}"),
                }
                if once || SHUTDOWN.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(interval.max(1)));
            }
            Ok(())
        }
        Command::Once { json } => {
            let transport = service::node_transport(&cfg, &identity)?;
            service::heartbeat(&transport, &store, &cfg, 5)?;
            service::push_inventory(&transport, &store, 5)?;
            let avail = clearml_agent::availability(&cfg, &store);
            let status = clearml_agent::status(&cfg);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "availability": match &avail {
                            Ok(a) => json!(a),
                            Err(e) => json!({"available": false, "reason": "ERROR", "detail": e.to_string()}),
                        },
                        "supervisor": match &status {
                            Ok(s) => json!(s),
                            Err(e) => json!({"state": "STOPPED", "error": e.to_string()}),
                        },
                    }))?
                );
            } else {
                match &avail {
                    Ok(a) if a.available => println!("available ({})", a.reason),
                    Ok(a) => println!("unavailable ({}): {}", a.reason, a.detail),
                    Err(e) => eprintln!("availability error: {e}"),
                }
            }
            Ok(())
        }
    }
}

fn hostname_default() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn print_control(res: &local::ControlResult) {
    println!(
        "{}",
        serde_json::to_string_pretty(&service::control_json(res)).unwrap_or_default()
    );
}

fn print_doctor(report: &crate::doctor::DoctorReport, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(report).unwrap_or_default()
        );
        return;
    }
    println!("healthy: {}", report.healthy);
    for c in &report.checks {
        println!(
            "[{}] {}: {}{}",
            if c.ok { "ok" } else { "FAIL" },
            c.name,
            c.detail,
            if c.fix.is_empty() {
                String::new()
            } else {
                format!(" — fix: {}", c.fix)
            }
        );
    }
}

fn print_privacy(_json: bool) {
    let facts = json!({
        "leaves_the_machine": [
            "node public key fingerprint, public key and hostname",
            "GPU inventory (uuid, model, vram, driver version)",
            "local state (AVAILABLE/PAUSED/DRAINING), policy booleans",
            "supervised ClearML Agent state (queue, pid, exit code)",
            "ClearML task results via the Ventero-managed ClearML queue"
        ],
        "never_leaves": [
            "node private signing key (identity/key.pem, mode 600)",
            "ClearML credentials (private clearml.conf, mode 600)",
            "host filesystem outside ClearML task workdirs",
            "unrelated processes, environment variables or secrets"
        ],
        "local_data": "~/.local/state/maritornes (state.db, identity, control.sock), ClearML Agent venv/config and ~/.config/maritornes/config.toml",
        "delete": "maritornes uninstall --confirm"
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&facts).unwrap_or_default()
    );
}

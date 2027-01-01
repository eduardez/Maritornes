//! Command line interface (clap derive).
//!
//! Subcommands: `enroll`, `status`, `doctor`, `pause`, `resume`, `drain`,
//! `stop --now`, `privacy`, `uninstall`. `status`, `doctor` and `privacy`
//! support `--json`.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::json;

use crate::config::Config;
use crate::identity::Identity;
use crate::local;
use crate::runtime::podman::PodmanRuntime;
use crate::runtime::Runtime;
use crate::service;
use crate::state::Store;
use crate::transport::{Transport, TransportConfig};

#[derive(Debug, Parser)]
#[command(
    name = "maritornes",
    version,
    about = "Community GPU node agent (executes locally, Ventero assigns)"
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
    /// Enroll this node with Ventero (CSR, approval, certificate storage)
    Enroll {
        /// Wait for admin approval (seconds)
        #[arg(long, default_value_t = 600)]
        wait: u64,
        /// Hostname presented in the certificate CN
        #[arg(long)]
        hostname: Option<String>,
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
    /// Pause the node (prevails over server instructions)
    Pause,
    /// Resume the node (unless draining)
    Resume,
    /// Drain: finish current work, accept no new offers
    Drain {
        /// Cancel the drain
        #[arg(long)]
        undo: bool,
    },
    /// Stop running attempts now (local control)
    Stop {
        /// Required: confirms immediate local stop
        #[arg(long)]
        now: bool,
    },
    /// Print what leaves the machine and how to delete local data
    Privacy {
        #[arg(long)]
        json: bool,
    },
    /// Print uninstall plan; `--confirm` deletes local state
    Uninstall {
        #[arg(long)]
        confirm: bool,
    },
    /// Run the node loop (heartbeat + claim) once and exit
    Once {
        #[arg(long)]
        json: bool,
    },
    /// Startup reconciliation: report local containers vs server view, then recover
    Reconcile {
        #[arg(long)]
        json: bool,
    },
    /// Run the node loop until stopped (heartbeat, reconcile, claim, lease)
    Run {
        /// Seconds between heartbeat/claim cycles
        #[arg(long, default_value_t = 10)]
        interval: u64,
        /// Run exactly one cycle (default in tests/CI)
        #[arg(long)]
        once: bool,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    let path = cli.config.unwrap_or_else(Config::default_path);
    // Commands that can run without an existing config (doctor/privacy/uninstall).
    match &cli.command {
        Command::Doctor { json } => {
            let report = service::doctor_with_inventory(&[], 5);
            print_doctor(&report, *json);
            return Ok(());
        }
        Command::Privacy { json } => {
            print_privacy(*json);
            return Ok(());
        }
        Command::Uninstall { confirm } => {
            let dir = default_state_dir();
            let plan = local::uninstall(&dir, *confirm)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "remove": plan.remove, "keep": plan.keep, "deleted": *confirm
                }))?
            );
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
            let fp = service::enroll_wait_and_issue(&cfg.server_url, &identity, code, &host, wait)?;
            // Newly enrolled nodes stay paused until local doctor + consent.
            store.set_paused(true)?;
            store.set_local_state("PAUSED")?;
            println!("Enrolled. Certificate fingerprint: {fp}");
            println!("Node is locally paused; run `maritornes doctor`, then `maritornes resume`.");
            Ok(())
        }
        Command::Status { json } => {
            let status = service::status(&cfg, &store, &identity)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "{} v{} state={} paused={} draining={} spool={}B open={} key={} cert={}",
                    status.node_name,
                    status.version,
                    status.local_state,
                    status.paused,
                    status.draining,
                    status.spool_bytes,
                    status.open_attempts,
                    status.key_fingerprint,
                    status.certificate_fingerprint.as_deref().unwrap_or("none")
                );
            }
            Ok(())
        }
        Command::Doctor { .. } => unreachable!(),
        Command::Pause => {
            let res = local::pause(&store)?;
            print_control(&res);
            Ok(())
        }
        Command::Resume => {
            let res = local::resume(&store)?;
            print_control(&res);
            Ok(())
        }
        Command::Drain { undo } => {
            let res = if undo {
                local::undrain(&store)?
            } else {
                local::drain(&store)?
            };
            print_control(&res);
            Ok(())
        }
        Command::Stop { now } => {
            if !now {
                anyhow::bail!("`maritornes stop` requires --now (immediate local stop)");
            }
            let runtime = PodmanRuntime::default();
            let res = local::stop_now(&store, &runtime, chrono::Utc::now())?;
            print_control(&res);
            Ok(())
        }
        Command::Privacy { json } => {
            print_privacy(json);
            Ok(())
        }
        Command::Uninstall { confirm } => {
            let plan = local::uninstall(&cfg.state_dir, confirm)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "remove": plan.remove, "keep": plan.keep, "deleted": confirm
                }))?
            );
            Ok(())
        }
        Command::Reconcile { json } => {
            let transport = service::node_transport(&cfg, &identity)?;
            let runtime = PodmanRuntime::default();
            let result = service::reconcile(&transport, &store, &runtime)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                println!("reconciled {}", result);
            }
            Ok(())
        }
        Command::Run { interval, once } => {
            let transport = service::node_transport(&cfg, &identity)?;
            let runtime = PodmanRuntime::default();
            // Serve pause/resume/drain/stop-now over the owner-only Unix socket.
            let socket = local::default_socket_path(&cfg.state_dir);
            let runtime_arc: std::sync::Arc<dyn Runtime + Send + Sync> =
                std::sync::Arc::new(PodmanRuntime::default());
            if let Err(e) = local::serve_control_socket(&socket, &cfg.state_db(), runtime_arc) {
                tracing::warn!("local control socket unavailable: {e}");
            }
            let _ = service::reconcile(&transport, &store, &runtime);
            loop {
                service::heartbeat(&transport, &store, &cfg, 5)?;
                let _ = service::push_inventory(&transport, &store, 5);
                // Renew leases for locally running attempts; a 409 means the
                // server expired the generation and we stop that container.
                // A finished container is reported with its result hashes; a
                // lease answer asking to cancel stops it and reports CANCELLED.
                for (attempt_id, generation, _state, container) in store.open_attempts()? {
                    let name = container
                        .clone()
                        .unwrap_or_else(|| crate::runtime::container_name(&attempt_id, generation));
                    if let Some(status) = runtime.inspect(&name).ok().flatten() {
                        if !status.running && status.exit_code.is_some() {
                            let _ = service::flush_attempt_events(&transport, &store, &attempt_id);
                            let workdir = cfg.state_dir.join("work").join(&attempt_id);
                            let outcome = if status.exit_code == Some(0) {
                                "FINISHED"
                            } else {
                                "FAILED"
                            };
                            let _ = service::report_finish(
                                &transport,
                                &store,
                                &attempt_id,
                                generation,
                                outcome,
                                status.exit_code,
                                &workdir,
                            );
                            continue;
                        }
                    }
                    match service::renew_lease(&transport, &attempt_id, generation) {
                        Ok(resp) => {
                            if resp.get("want_checkpoint").and_then(|v| v.as_bool()) == Some(true) {
                                let _ = service::save_checkpoint(
                                    &store,
                                    &attempt_id,
                                    &json!({ "requested_at": chrono::Utc::now().to_rfc3339() }),
                                );
                            }
                            if resp.get("want_cancel").and_then(|v| v.as_bool()) == Some(true) {
                                runtime.stop(&name).ok();
                                let workdir = cfg.state_dir.join("work").join(&attempt_id);
                                let _ = service::report_finish(
                                    &transport,
                                    &store,
                                    &attempt_id,
                                    generation,
                                    "CANCELLED",
                                    Some(143),
                                    &workdir,
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(attempt = %attempt_id, "lease renew failed: {e}");
                            runtime.stop(&name).ok();
                            store
                                .finish_attempt(&attempt_id, generation, 1, chrono::Utc::now())
                                .ok();
                        }
                    }
                }
                match service::claim_once(&transport, &store, &runtime, &cfg, None) {
                    Ok(outcome) => tracing::info!(%outcome, "claim cycle"),
                    Err(e) => tracing::warn!("claim cycle failed: {e}"),
                }
                if once {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(interval.max(1)));
            }
            Ok(())
        }
        Command::Once { json } => {
            let transport = service::node_transport(&cfg, &identity)?;
            service::heartbeat(&transport, &store, &cfg, 5)?;
            let runtime = PodmanRuntime::default();
            // Flush any spooled telemetry from a previous offline run first.
            for (attempt_id, generation, _state, _container) in store.open_attempts()? {
                let _ = service::flush_attempt_events(&transport, &store, &attempt_id);
                let _ = generation;
            }
            let outcome = service::claim_once(&transport, &store, &runtime, &cfg, None)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "outcome": outcome }))?
                );
            } else {
                println!("{outcome}");
            }
            Ok(())
        }
    }
}

fn default_state_dir() -> std::path::PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        return std::path::PathBuf::from(xdg).join("maritornes");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    std::path::PathBuf::from(home).join(".local/state/maritornes")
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
            "node certificate fingerprint and hostname",
            "GPU inventory (uuid, model, vram, driver version)",
            "local state (AVAILABLE/PAUSED/DRAINING), policy booleans",
            "attempt telemetry (metrics/events/artifacts referenced by attempt id)",
            "container exit codes and terminal state for assigned attempts"
        ],
        "never_leaves": [
            "node private key (identity/key.pem, mode 600)",
            "host filesystem outside the attempt workdir",
            "unrelated processes, credentials, environment variables",
            "training dataset contents not uploaded as a job artifact"
        ],
        "local_data": "~/.local/state/maritornes (state.db, spool, identity) and ~/.config/maritornes/config.toml",
        "delete": "maritornes uninstall --confirm"
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&facts).unwrap_or_default()
    );
}

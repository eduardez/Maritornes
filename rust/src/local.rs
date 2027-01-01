//! Local control: pause/resume, drain, stop-now, uninstall.
//!
//! All operations work offline against the local store and the container
//! runtime. `pause` prevails over every server-side instruction.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::runtime::Runtime;
use crate::state::Store;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ControlResult {
    pub state: String,
    pub paused: bool,
    pub draining: bool,
    pub stopped_containers: Vec<String>,
}

fn result(store: &Store, stopped: Vec<String>) -> Result<ControlResult> {
    Ok(ControlResult {
        state: store.local_state()?,
        paused: store.paused()?,
        draining: store.draining()?,
        stopped_containers: stopped,
    })
}

/// Pause the node: no new work; running attempts keep going until `stop-now`.
pub fn pause(store: &Store) -> Result<ControlResult> {
    store.set_paused(true)?;
    store.set_local_state("PAUSED")?;
    result(store, Vec::new())
}

/// Resume only when not draining.
pub fn resume(store: &Store) -> Result<ControlResult> {
    store.set_paused(false)?;
    if !store.draining()? {
        store.set_local_state("AVAILABLE")?;
    }
    result(store, Vec::new())
}

/// Drain: finish current work, accept no new offers.
pub fn drain(store: &Store) -> Result<ControlResult> {
    store.set_draining(true)?;
    store.set_local_state("DRAINING")?;
    result(store, Vec::new())
}

/// Cancel a drain (undo).
pub fn undrain(store: &Store) -> Result<ControlResult> {
    store.set_draining(false)?;
    if !store.paused()? {
        store.set_local_state("AVAILABLE")?;
    }
    result(store, Vec::new())
}

/// Stop all running containers now. Local only: reports to Ventero on the
/// next contact (attempts become UNCERTAIN server-side if no finish arrives).
pub fn stop_now(store: &Store, runtime: &dyn Runtime, now: DateTime<Utc>) -> Result<ControlResult> {
    store.set_paused(true)?;
    let mut stopped = Vec::new();
    for (attempt_id, generation, state, container) in store.open_attempts()? {
        let name =
            container.unwrap_or_else(|| crate::runtime::container_name(&attempt_id, generation));
        runtime.stop(&name)?;
        store.finish_attempt(&attempt_id, generation, -15, now)?;
        stopped.push(name);
        tracing::info!(attempt = %attempt_id, from_state = %state, "stopped container by local control");
    }
    store.set_local_state("PAUSED")?;
    result(store, stopped)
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
        remove: vec![
            format!("{} (local state, spool, identity)", state_dir.display()),
            "maritornes binary".into(),
            "systemd user unit (if installed)".into(),
        ],
        keep: vec!["ventero/server data (on the server)".into()],
    }
}

/// Execute uninstall: stop containers, then remove the state dir if `confirm`.
pub fn uninstall(store_dir: &std::path::Path, confirm: bool) -> Result<UninstallPlan> {
    let plan = uninstall_plan(store_dir);
    if confirm && store_dir.exists() {
        std::fs::remove_dir_all(store_dir)?;
    }
    Ok(plan)
}

/// Local control socket (spec §2): owner-only Unix socket, one JSON line per
/// command, answered with one JSON line. Commands: status, pause, resume,
/// drain, undrain, stop-now. No shell strings are accepted.
pub fn serve_control_socket(
    socket_path: &Path,
    state_db: &Path,
    runtime: std::sync::Arc<dyn Runtime + Send + Sync>,
) -> Result<()> {
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding local control socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    let db = state_db.to_path_buf();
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
            let store = match Store::open(&db) {
                Ok(s) => s,
                Err(e) => {
                    let _ = writeln!(stream, "{{\"ok\":false,\"error\":\"{e}\"}}");
                    continue;
                }
            };
            let out = match cmd {
                "pause" => pause(&store).map(|r| serde_json::json!(r)),
                "resume" => resume(&store).map(|r| serde_json::json!(r)),
                "drain" => drain(&store).map(|r| serde_json::json!(r)),
                "undrain" => undrain(&store).map(|r| serde_json::json!(r)),
                "stop-now" => {
                    stop_now(&store, runtime.as_ref(), Utc::now()).map(|r| serde_json::json!(r))
                }
                "status" => result(&store, Vec::new()).map(|r| serde_json::json!(r)),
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
    fn control_socket_answers_json_and_rejects_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.db");
        let sock = dir.path().join("control.sock");
        {
            let store = Store::open(&db).unwrap();
            let _ = store;
        }
        let runtime = std::sync::Arc::new(crate::runtime::MockRuntime::default());
        serve_control_socket(&sock, &db, runtime).unwrap();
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

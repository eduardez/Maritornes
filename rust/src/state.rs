//! Local durable state in SQLite (`<state_dir>/state.db`).
//!
//! Maritornes no longer schedules or executes jobs; ClearML owns queues and
//! assignment. Local state only keeps node control flags (`paused`,
//! `draining`, `local_state`), monotonic inventory revision and ad hoc metadata.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

pub const NODE_STATES: [&str; 6] = [
    "AVAILABLE",
    "BUSY",
    "PAUSED",
    "DRAINING",
    "OFFLINE",
    "UNCERTAIN",
];

pub struct Store {
    conn: Connection,
}

fn migrations() -> rusqlite_migration::Migrations<'static> {
    use rusqlite_migration::{Migrations, M};
    Migrations::new(vec![M::up(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
    .down("DROP TABLE meta;")])
}

impl Store {
    pub fn open(path: &std::path::Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating state dir {}", parent.display()))?;
        }
        let mut conn =
            Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        migrations()
            .to_latest(&mut conn)
            .context("running local migrations")?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        migrations().to_latest(&mut conn)?;
        Ok(Self { conn })
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn local_state(&self) -> Result<String> {
        Ok(self
            .get_meta("local_state")?
            .unwrap_or_else(|| "OFFLINE".into()))
    }

    pub fn set_local_state(&self, state: &str) -> Result<()> {
        if !NODE_STATES.contains(&state) {
            anyhow::bail!("unknown local state: {state}");
        }
        self.set_meta("local_state", state)
    }

    pub fn paused(&self) -> Result<bool> {
        // Legacy consent to the old executor does not authorize ClearML Agent.
        Ok(self.get_meta("clearml_paused")?.as_deref() != Some("0"))
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.set_meta("clearml_paused", if paused { "1" } else { "0" })
    }

    pub fn draining(&self) -> Result<bool> {
        Ok(self.get_meta("draining")?.as_deref() == Some("1"))
    }

    pub fn set_draining(&self, draining: bool) -> Result<()> {
        self.set_meta("draining", if draining { "1" } else { "0" })
    }
}

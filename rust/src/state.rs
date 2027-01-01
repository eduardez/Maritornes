//! Local durable state in SQLite (`<state_dir>/state.db`).
//!
//! Everything that must survive a crash is persisted here before acting:
//! offers, start intents, attempts, spool events and the local node state.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};

use crate::policy::{Decision, Offer, Reason};

pub const NODE_STATES: [&str; 6] = [
    "AVAILABLE",
    "BUSY",
    "PAUSED",
    "DRAINING",
    "OFFLINE",
    "UNCERTAIN",
];

/// Bounded spool: maximum bytes of queued events (256 MiB).
pub const SPOOL_MAX_BYTES: i64 = 256 * 1024 * 1024;

/// An open (non-FINISHED) attempt row: id, generation, state, container.
pub type OpenAttempt = (String, i64, String, Option<String>);
/// A pending spool row: id, attempt_id, stream, seq, body.
pub type PendingEvent = (i64, String, String, i64, String);

pub struct Store {
    conn: Connection,
}

fn migrations() -> rusqlite_migration::Migrations<'static> {
    use rusqlite_migration::{Migrations, M};
    Migrations::new(vec![
        M::up(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE offers (
                attempt_id TEXT PRIMARY KEY,
                generation INTEGER NOT NULL,
                gpu_uuid TEXT NOT NULL,
                image_digest TEXT NOT NULL,
                expires_at TEXT NOT NULL,
                issued_at TEXT,
                received_at TEXT NOT NULL,
                decision_allowed INTEGER NOT NULL,
                decision_reason TEXT NOT NULL,
                decision_detail TEXT NOT NULL
             );
             CREATE TABLE intents (
                attempt_id TEXT NOT NULL,
                generation INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (attempt_id, generation)
             );
             CREATE TABLE attempts (
                attempt_id TEXT PRIMARY KEY,
                generation INTEGER NOT NULL,
                state TEXT NOT NULL,
                container TEXT,
                started_at TEXT,
                ended_at TEXT,
                exit_code INTEGER
             );
             CREATE TABLE spool (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                attempt_id TEXT NOT NULL,
                stream TEXT NOT NULL,
                seq INTEGER NOT NULL,
                body TEXT NOT NULL,
                bytes INTEGER NOT NULL,
                created_at TEXT NOT NULL,
                sent_at TEXT,
                UNIQUE (attempt_id, stream, seq)
             );",
        )
        .down("DROP TABLE spool; DROP TABLE attempts; DROP TABLE intents; DROP TABLE offers; DROP TABLE meta;"),
    ])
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

    // --- local node state -------------------------------------------------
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
        Ok(self.get_meta("paused")?.as_deref() == Some("1"))
    }

    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.set_meta("paused", if paused { "1" } else { "0" })
    }

    pub fn draining(&self) -> Result<bool> {
        Ok(self.get_meta("draining")?.as_deref() == Some("1"))
    }

    pub fn set_draining(&self, draining: bool) -> Result<()> {
        self.set_meta("draining", if draining { "1" } else { "0" })
    }

    // --- offers and decisions --------------------------------------------
    pub fn save_offer(&self, offer: &Offer, decision: &Decision, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO offers (attempt_id, generation, gpu_uuid, image_digest, expires_at,
                                 issued_at, received_at, decision_allowed, decision_reason,
                                 decision_detail)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(attempt_id) DO UPDATE SET
                generation = excluded.generation, gpu_uuid = excluded.gpu_uuid,
                image_digest = excluded.image_digest, expires_at = excluded.expires_at,
                issued_at = excluded.issued_at, received_at = excluded.received_at,
                decision_allowed = excluded.decision_allowed,
                decision_reason = excluded.decision_reason,
                decision_detail = excluded.decision_detail",
            params![
                offer.attempt_id,
                offer.generation,
                offer.gpu_uuid,
                offer.image_digest,
                offer.expires_at.to_rfc3339(),
                offer.issued_at.map(|d| d.to_rfc3339()),
                now.to_rfc3339(),
                decision.allowed as i64,
                format!("{:?}", decision.reason).to_uppercase(),
                decision.detail,
            ],
        )?;
        Ok(())
    }

    pub fn offer_decision(&self, attempt_id: &str) -> Result<Option<(i64, Reason)>> {
        let row: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT decision_allowed, decision_reason FROM offers WHERE attempt_id = ?1",
                params![attempt_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(allowed, reason)| (allowed, reason_from_str(&reason))))
    }

    // --- start intents and attempts --------------------------------------
    /// Persist the intent to start BEFORE creating the container.
    pub fn record_intent(
        &self,
        attempt_id: &str,
        generation: i64,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO intents (attempt_id, generation, created_at)
             VALUES (?1, ?2, ?3)",
            params![attempt_id, generation, now.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn pending_intents(&self) -> Result<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT i.attempt_id, i.generation FROM intents i
             LEFT JOIN attempts a ON a.attempt_id = i.attempt_id
             WHERE a.attempt_id IS NULL OR a.state = 'STARTING'
             ORDER BY i.created_at",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn record_attempt_start(
        &self,
        attempt_id: &str,
        generation: i64,
        container: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO attempts (attempt_id, generation, state, container, started_at)
             VALUES (?1, ?2, 'RUNNING', ?3, ?4)
             ON CONFLICT(attempt_id) DO UPDATE SET
                generation = excluded.generation, state = 'RUNNING',
                container = excluded.container,
                started_at = COALESCE(attempts.started_at, excluded.started_at)",
            params![attempt_id, generation, container, now.to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn finish_attempt(
        &self,
        attempt_id: &str,
        generation: i64,
        exit_code: i32,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO attempts (attempt_id, generation, state, ended_at, exit_code)
             VALUES (?1, ?2, 'FINISHED', ?3, ?4)
             ON CONFLICT(attempt_id) DO UPDATE SET
                generation = excluded.generation, state = 'FINISHED',
                ended_at = excluded.ended_at, exit_code = excluded.exit_code",
            params![attempt_id, generation, now.to_rfc3339(), exit_code],
        )?;
        Ok(())
    }

    /// Open (non-FINISHED) attempts, used for recovery after restart.
    pub fn open_attempts(&self) -> Result<Vec<OpenAttempt>> {
        let mut stmt = self.conn.prepare(
            "SELECT attempt_id, generation, state, container FROM attempts
             WHERE state != 'FINISHED' ORDER BY started_at",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // --- bounded spool ----------------------------------------------------
    /// Append an event; deduplicate by (attempt, stream, seq).
    /// Returns Ok(true) when inserted, Ok(false) when it was a duplicate.
    pub fn spool_push(
        &self,
        attempt_id: &str,
        stream: &str,
        seq: i64,
        body: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let bytes = body.len() as i64;
        let used: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(bytes),0) FROM spool WHERE sent_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        if used + bytes > SPOOL_MAX_BYTES {
            anyhow::bail!("spool full ({used} + {bytes} > {SPOOL_MAX_BYTES}); refusing event");
        }
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO spool (attempt_id, stream, seq, body, bytes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![attempt_id, stream, seq, body, bytes, now.to_rfc3339()],
        )?;
        Ok(inserted == 1)
    }

    pub fn spool_pending(&self, limit: usize) -> Result<Vec<PendingEvent>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, attempt_id, stream, seq, body FROM spool
             WHERE sent_at IS NULL ORDER BY id LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn spool_mark_sent(&self, ids: &[i64], now: DateTime<Utc>) -> Result<()> {
        for id in ids {
            self.conn.execute(
                "UPDATE spool SET sent_at = ?1 WHERE id = ?2",
                params![now.to_rfc3339(), id],
            )?;
        }
        Ok(())
    }

    pub fn spool_used_bytes(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(bytes),0) FROM spool WHERE sent_at IS NULL",
            [],
            |r| r.get(0),
        )?)
    }

    /// Drop oldest operational samples when spool exceeds the cap.
    pub fn spool_evict_oldest(&self) -> Result<usize> {
        let used = self.spool_used_bytes()?;
        if used <= SPOOL_MAX_BYTES {
            return Ok(0);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT id, bytes FROM spool WHERE sent_at IS NULL ORDER BY id LIMIT 100")?;
        let victims = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);
        let mut freed = 0i64;
        let mut count = 0;
        for (id, bytes) in victims {
            if used - freed <= SPOOL_MAX_BYTES {
                break;
            }
            self.conn
                .execute("DELETE FROM spool WHERE id = ?1", params![id])?;
            freed += bytes;
            count += 1;
        }
        Ok(count)
    }
}

fn reason_from_str(s: &str) -> Reason {
    match s {
        "OK" => Reason::Ok,
        "LOCAL_PAUSED" => Reason::LocalPaused,
        "DRAINING" => Reason::Draining,
        "OFFER_EXPIRED" => Reason::OfferExpired,
        "OFFER_STALE" => Reason::OfferStale,
        "DIGEST_NOT_ALLOWED" => Reason::DigestNotAllowed,
        "OUTSIDE_WINDOW" => Reason::OutsideWindow,
        "BATTERY_LOW" => Reason::BatteryLow,
        "MISSING_OBSERVATION" => Reason::MissingObservation,
        "OBSERVATION_STALE" => Reason::ObservationStale,
        "GPU_MISMATCH" => Reason::GpuMismatch,
        _ => Reason::MissingObservation,
    }
}

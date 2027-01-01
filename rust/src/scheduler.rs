//! Local attempt scheduler.
//!
//! Ventero assigns; this scheduler only executes the locally validated
//! decision of [`crate::policy::evaluate`]: persist the offer, persist the
//! start intent, create the container, start it. Recovery after a restart
//! finds existing containers by deterministic name before creating new ones.

use anyhow::Result;
use chrono::{DateTime, Utc};

use crate::policy::{self, Decision, LocalPolicy, Observation, Offer};
use crate::runtime::{container_name, RunSpec, Runtime};
use crate::state::Store;

/// Persist the offer and its deterministic decision.
pub fn accept_offer(
    store: &Store,
    policy: &LocalPolicy,
    offer: &Offer,
    obs: &Observation,
    now: DateTime<Utc>,
) -> Result<Decision> {
    let decision = policy::evaluate(policy, Some(offer), obs, now);
    store.save_offer(offer, &decision, now)?;
    Ok(decision)
}

/// Start an attempt: intent is persisted BEFORE any container is created.
/// Returns the container name.
pub fn start_attempt(
    store: &Store,
    runtime: &dyn Runtime,
    offer: &Offer,
    spec: &RunSpec,
    now: DateTime<Utc>,
) -> Result<String> {
    store.record_intent(&offer.attempt_id, offer.generation, now)?;
    let prepared = runtime.prepare(spec)?;
    runtime.start(&prepared.name)?;
    store.record_attempt_start(&offer.attempt_id, offer.generation, &prepared.name, now)?;
    Ok(prepared.name)
}

/// Recovery: for each open local attempt, find its existing container before
/// creating anything. Returns (attempt_id, container, running).
pub fn recover(
    store: &Store,
    runtime: &dyn Runtime,
    now: DateTime<Utc>,
) -> Result<Vec<(String, String, bool)>> {
    let mut found = Vec::new();
    for (attempt_id, generation, _state, container) in store.open_attempts()? {
        let name = container
            .clone()
            .unwrap_or_else(|| container_name(&attempt_id, generation));
        let running = runtime.inspect(&name)?.map(|s| s.running).unwrap_or(false);
        store.record_intent(&attempt_id, generation, now)?;
        if running {
            store.record_attempt_start(&attempt_id, generation, &name, now)?;
        }
        found.push((attempt_id, name, running));
    }
    Ok(found)
}

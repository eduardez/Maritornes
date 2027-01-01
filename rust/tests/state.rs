//! State/recovery tests: SQLite persistence across reopen, intent-before-start,
//! recovery finds existing container, retries increment generation, bounded spool.

use chrono::{TimeZone, Utc};
use maritornes::policy::{LocalPolicy, Observation, Offer};
use maritornes::runtime::{container_name, MockRuntime, RunSpec};
use maritornes::scheduler;
use maritornes::spool;
use maritornes::state::Store;

fn spec(attempt: &str, generation: i64) -> RunSpec {
    RunSpec {
        attempt_id: attempt.into(),
        generation,
        image_ref: "registry.example/golfo@sha256:abc".into(),
        gpu_uuid: "GPU-1".into(),
        command: vec!["train".into()],
        workdir: "/tmp/work".into(),
        tmpfs_mb: 256,
        cpus: 2,
        memory_mb: 4096,
        pids_limit: 256,
    }
}

#[test]
fn persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = Store::open(&path).unwrap();
        store.set_paused(true).unwrap();
        store.set_local_state("PAUSED").unwrap();
        store
            .record_attempt_start("att-1", 2, "maritornes-att-1-g2", Utc::now())
            .unwrap();
    }
    let reopened = Store::open(&path).unwrap();
    assert!(reopened.paused().unwrap());
    assert_eq!(reopened.local_state().unwrap(), "PAUSED");
    let open = reopened.open_attempts().unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].0, "att-1");
    assert_eq!(open[0].1, 2);
}

#[test]
fn intent_persisted_before_container_and_recovered_without_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    let store = Store::open(&path).unwrap();
    let runtime = MockRuntime::default();
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let offer = Offer {
        attempt_id: "att-9".into(),
        generation: 1,
        gpu_uuid: "GPU-1".into(),
        image_digest: "sha256:abc".into(),
        expires_at: now + chrono::Duration::seconds(60),
        issued_at: Some(now),
        image_ref: String::new(),
        trust_profile: String::new(),
        vram_gb_required: 0,
        accelerator: None,
        command: Vec::new(),
    };
    let decision = scheduler::accept_offer(
        &store,
        &LocalPolicy::default(),
        &offer,
        &Observation {
            gpu_uuid: Some("GPU-1".into()),
            observed_at: Some(now),
            battery_percent: None,
        },
        now,
    )
    .unwrap();
    assert!(decision.allowed);
    assert_eq!(store.offer_decision("att-9").unwrap().unwrap().0, 1);

    let name = scheduler::start_attempt(&store, &runtime, &offer, &spec("att-9", 1), now).unwrap();
    assert_eq!(name, container_name("att-9", 1));
    assert_eq!(runtime.started(), vec![name.clone()]);

    // Simulate a crash/restart: reopen the same db and recover.
    drop(store);
    let reopened = Store::open(&path).unwrap();
    let found = scheduler::recover(&reopened, &runtime, now).unwrap();
    assert_eq!(found, vec![("att-9".to_string(), name.clone(), true)]);
    // Recovery did not create a duplicate container.
    assert_eq!(runtime.created().len(), 1);
    assert!(reopened
        .pending_intents()
        .unwrap()
        .iter()
        .all(|(a, _)| a == "att-9"));
}

#[test]
fn retry_increments_generation_and_uses_new_name() {
    let store = Store::open_in_memory().unwrap();
    let runtime = MockRuntime::default();
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let mut offer = Offer {
        attempt_id: "att-2".into(),
        generation: 1,
        gpu_uuid: "GPU-1".into(),
        image_digest: "sha256:abc".into(),
        expires_at: now + chrono::Duration::seconds(600),
        issued_at: Some(now),
        image_ref: String::new(),
        trust_profile: String::new(),
        vram_gb_required: 0,
        accelerator: None,
        command: Vec::new(),
    };
    let s1 = spec("att-2", 1);
    scheduler::start_attempt(&store, &runtime, &offer, &s1, now).unwrap();
    store.finish_attempt("att-2", 1, 1, now).unwrap();
    offer.generation = 2;
    let s2 = spec("att-2", 2);
    let name2 = scheduler::start_attempt(&store, &runtime, &offer, &s2, now).unwrap();
    assert_ne!(name2, container_name("att-2", 1));
    assert_eq!(name2, container_name("att-2", 2));
    assert_eq!(runtime.created().len(), 2);
}

#[test]
fn spool_validates_dedups_and_caps() {
    let store = Store::open_in_memory().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let body = r#"{"v":1,"seq":1,"kind":"metric","metric":"loss","step":1,"value":0.5}
{"v":1,"seq":2,"kind":"metric","metric":"loss","step":2,"value":0.4}
not json
{"v":2,"seq":3,"kind":"metric","metric":"loss","value":0.3}"#;
    let report = spool::ingest_jsonl(&store, "att-1", "train", body, now).unwrap();
    assert_eq!(report.accepted, 2);
    assert_eq!(report.rejected, 2);
    // Duplicate (stream, seq) drops.
    let again = spool::ingest_jsonl(
        &store,
        "att-1",
        "train",
        r#"{"v":1,"seq":1,"kind":"metric","metric":"loss","value":0.9}"#,
        now,
    )
    .unwrap();
    assert_eq!(again.duplicates, 1);
    assert_eq!(again.accepted, 0);
    // Non-finite / bad shape rejected.
    assert!(spool::validate_v1(
        &serde_json::json!({"v":1,"seq":1,"kind":"metric","metric":"x","value":"NaN"})
    )
    .is_err());
    // Batch too large rejected wholesale.
    let big = "x".repeat(spool::MAX_BATCH_BYTES + 1);
    assert!(spool::ingest_jsonl(&store, "att-1", "train", &big, now).is_err());
}

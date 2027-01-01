//! State tests: SQLite persistence across reopen, pause/drain flags, local
//! state validation and metadata (inventory revision, arbitrary meta keys).

use maritornes::state::Store;

#[test]
fn persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.db");
    {
        let store = Store::open(&path).unwrap();
        store.set_paused(true).unwrap();
        store.set_local_state("PAUSED").unwrap();
        store.set_draining(true).unwrap();
        store.set_meta("inventory_revision", "7").unwrap();
    }
    let reopened = Store::open(&path).unwrap();
    assert!(reopened.paused().unwrap());
    assert_eq!(reopened.local_state().unwrap(), "PAUSED");
    assert!(reopened.draining().unwrap());
    assert_eq!(
        reopened.get_meta("inventory_revision").unwrap().as_deref(),
        Some("7")
    );
}

#[test]
fn requires_explicit_consent_even_after_a_legacy_upgrade() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.local_state().unwrap(), "OFFLINE");
    assert!(store.paused().unwrap());
    store.set_meta("paused", "0").unwrap();
    assert!(store.paused().unwrap());
    assert!(!store.draining().unwrap());
    assert!(store.set_local_state("BOGUS").is_err());
    store.set_local_state("AVAILABLE").unwrap();
    assert_eq!(store.local_state().unwrap(), "AVAILABLE");
    store.set_paused(false).unwrap();
    assert!(!store.paused().unwrap());
}

#[test]
fn meta_upsert_overwrites() {
    let store = Store::open_in_memory().unwrap();
    assert_eq!(store.get_meta("k").unwrap(), None);
    store.set_meta("k", "a").unwrap();
    store.set_meta("k", "b").unwrap();
    assert_eq!(store.get_meta("k").unwrap().as_deref(), Some("b"));
}

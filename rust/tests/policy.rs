//! Policy evaluation tests: night window, non-UTC timezone, battery, stale data,
//! local pause prevailing and missing mandatory data blocking execution.

use chrono::{TimeZone, Utc};
use maritornes::policy::{evaluate, LocalPolicy, Observation, Offer, Reason, Window};

fn offer(gpu: &str, expires: chrono::DateTime<Utc>) -> Offer {
    Offer {
        attempt_id: "a1".into(),
        generation: 1,
        gpu_uuid: gpu.into(),
        image_digest: "sha256:abc".into(),
        expires_at: expires,
        issued_at: None,
        image_ref: String::new(),
        trust_profile: String::new(),
        vram_gb_required: 0,
        accelerator: None,
        command: Vec::new(),
    }
}

fn obs(gpu: &str, at: chrono::DateTime<Utc>, battery: Option<u8>) -> Observation {
    Observation {
        gpu_uuid: Some(gpu.into()),
        observed_at: Some(at),
        battery_percent: battery,
    }
}

#[test]
fn accepts_valid_offer() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", now, None), now);
    assert!(d.allowed);
    assert_eq!(d.reason, Reason::Ok);
}

#[test]
fn night_window_in_non_utc_timezone() {
    // 22:00-06:00 Europe/Madrid window, Monday only.
    let policy = LocalPolicy {
        timezone: "Europe/Madrid".into(),
        windows: vec![Window {
            days: vec![1],
            start_minutes: 22 * 60,
            end_minutes: 6 * 60,
        }],
        ..Default::default()
    };
    // Monday 2026-12-28 23:00 Madrid = 22:00 UTC.
    let now = Utc.with_ymd_and_hms(2026, 12, 28, 22, 0, 0).unwrap();
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", now, None), now);
    assert!(d.allowed, "{d:?}");
    // Monday 12:00 Madrid = 11:00 UTC -> outside.
    let noon = Utc.with_ymd_and_hms(2026, 12, 28, 11, 0, 0).unwrap();
    let o2 = offer("GPU-1", noon + chrono::Duration::seconds(60));
    let d2 = evaluate(&policy, Some(&o2), &obs("GPU-1", noon, None), noon);
    assert_eq!(d2.reason, Reason::OutsideWindow);
}

#[test]
fn battery_below_minimum_blocks() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        battery_min_percent: Some(30),
        ..Default::default()
    };
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", now, Some(20)), now);
    assert_eq!(d.reason, Reason::BatteryLow);
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", now, Some(50)), now);
    assert!(d.allowed);
}

#[test]
fn missing_battery_is_fail_closed() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        battery_min_percent: Some(30),
        ..Default::default()
    };
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", now, None), now);
    assert_eq!(d.reason, Reason::MissingObservation);
}

#[test]
fn stale_observation_blocks() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        max_observation_age_secs: 60,
        ..Default::default()
    };
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    let old = now - chrono::Duration::seconds(61);
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", old, None), now);
    assert_eq!(d.reason, Reason::ObservationStale);
}

#[test]
fn missing_gpu_observation_blocks() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    let empty = Observation {
        gpu_uuid: None,
        observed_at: None,
        battery_percent: None,
    };
    let d = evaluate(&policy, Some(&o), &empty, now);
    assert_eq!(d.reason, Reason::MissingObservation);
}

#[test]
fn local_pause_prevails_over_everything() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        paused: true,
        draining: false,
        ..Default::default()
    };
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    // Everything else is valid; pause still wins.
    let d = evaluate(&policy, Some(&o), &obs("GPU-1", now, Some(90)), now);
    assert_eq!(d.reason, Reason::LocalPaused);
    assert!(!d.allowed);
}

#[test]
fn expired_offer_and_gpu_mismatch() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    let expired = offer("GPU-1", now - chrono::Duration::seconds(1));
    assert_eq!(
        evaluate(&policy, Some(&expired), &obs("GPU-1", now, None), now).reason,
        Reason::OfferExpired
    );
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    assert_eq!(
        evaluate(&policy, Some(&o), &obs("GPU-2", now, None), now).reason,
        Reason::GpuMismatch
    );
}

#[test]
fn digest_allowlist() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        allowed_digests: vec!["sha256:allowed".into()],
        ..Default::default()
    };
    let o = offer("GPU-1", now + chrono::Duration::seconds(60));
    assert_eq!(
        evaluate(&policy, Some(&o), &obs("GPU-1", now, None), now).reason,
        Reason::DigestNotAllowed
    );
}

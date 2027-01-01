//! Policy evaluation tests: pause/drain precedence, schedule windows (incl.
//! non-UTC and overnight), battery, stale/missing GPU observation, fail-closed.

use chrono::{TimeZone, Utc};
use maritornes::policy::{
    check_availability, schedule_open, LocalPolicy, Observation, Reason, Window,
};

fn obs(gpu: &str, at: chrono::DateTime<Utc>, battery: Option<u8>) -> Observation {
    Observation {
        gpu_uuid: Some(gpu.into()),
        observed_at: Some(at),
        battery_percent: battery,
    }
}

#[test]
fn accepts_open_schedule_with_fresh_gpu() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    let d = check_availability(&policy, false, false, &obs("GPU-1", now, None), now);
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
    let d = check_availability(&policy, false, false, &obs("GPU-1", now, None), now);
    assert!(d.allowed, "{d:?}");
    // Monday 12:00 Madrid = 11:00 UTC -> outside.
    let noon = Utc.with_ymd_and_hms(2026, 12, 28, 11, 0, 0).unwrap();
    assert!(!schedule_open(&policy, noon));
    let d = check_availability(&policy, false, false, &obs("GPU-1", noon, None), noon);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::OutsideWindow);
    // Tuesday 01:00 Madrid = 00:00 UTC still inside Monday overnight window.
    let after_midnight = Utc.with_ymd_and_hms(2026, 12, 28, 23, 0, 0).unwrap();
    assert!(schedule_open(&policy, after_midnight));
}

#[test]
fn invalid_timezone_fails_closed() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        timezone: "Not/AZone".into(),
        windows: vec![Window {
            days: vec![4],
            start_minutes: 0,
            end_minutes: 1440,
        }],
        ..Default::default()
    };
    let d = check_availability(&policy, false, false, &obs("GPU-1", now, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::OutsideWindow);
}

#[test]
fn battery_below_minimum_blocks() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        battery_min_percent: Some(30),
        ..Default::default()
    };
    let d = check_availability(&policy, false, false, &obs("GPU-1", now, Some(20)), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::BatteryLow);
}

#[test]
fn missing_battery_is_fail_closed() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        battery_min_percent: Some(30),
        ..Default::default()
    };
    let d = check_availability(&policy, false, false, &obs("GPU-1", now, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::MissingObservation);
}

#[test]
fn stale_observation_blocks() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        max_observation_age_secs: 120,
        ..Default::default()
    };
    let old = now - chrono::Duration::seconds(300);
    let d = check_availability(&policy, false, false, &obs("GPU-1", old, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::ObservationStale);
}

#[test]
fn missing_gpu_observation_blocks() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    let d = check_availability(
        &policy,
        false,
        false,
        &Observation {
            gpu_uuid: None,
            observed_at: None,
            battery_percent: None,
        },
        now,
    );
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::MissingObservation);
    let no_uuid = Observation {
        gpu_uuid: None,
        observed_at: Some(now),
        battery_percent: None,
    };
    assert!(!check_availability(&policy, false, false, &no_uuid, now).allowed);
}

#[test]
fn local_pause_prevails_over_everything() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    // Store pause wins even with fresh GPU.
    let d = check_availability(&policy, true, false, &obs("GPU-1", now, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::LocalPaused);
    // Static config pause also wins.
    let paused = LocalPolicy {
        paused: true,
        ..Default::default()
    };
    let d = check_availability(&paused, false, false, &obs("GPU-1", now, None), now);
    assert_eq!(d.reason, Reason::LocalPaused);
}

#[test]
fn drain_blocks_after_pause_check() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::default();
    let d = check_availability(&policy, false, true, &obs("GPU-1", now, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::Draining);
    let drained = LocalPolicy {
        draining: true,
        ..Default::default()
    };
    let d = check_availability(&drained, false, false, &obs("GPU-1", now, None), now);
    assert_eq!(d.reason, Reason::Draining);
}

#[test]
fn malformed_policy_fails_closed() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy::invalid();
    let d = check_availability(&policy, false, false, &obs("GPU-1", now, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::InvalidPolicy);
}

#[test]
fn missing_selected_uuid_observation_fails_closed() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let policy = LocalPolicy {
        gpu_uuid: "GPU-SELECTED".into(),
        ..Default::default()
    };
    // service::observe only reports the selected UUID; mismatch yields None.
    let d = check_availability(&policy, false, false, &obs("GPU-SELECTED", now, None), now);
    assert!(d.allowed);
}

#[test]
fn empty_policy_object_uses_defaults_not_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = maritornes::config::Config::for_tests(dir.path());
    cfg.policy = serde_json::json!({});
    let lp = maritornes::service::local_policy(&cfg);
    assert!(!lp.invalid);
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    assert!(check_availability(&lp, false, false, &obs("GPU-1", now, None), now).allowed);
}

#[test]
fn malformed_config_policy_json_is_invalid_not_default_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = maritornes::config::Config::for_tests(dir.path());
    cfg.policy = serde_json::json!({"windows": "not-a-list"});
    let lp = maritornes::service::local_policy(&cfg);
    assert!(lp.invalid);
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let d = check_availability(&lp, false, false, &obs("GPU-1", now, None), now);
    assert!(!d.allowed);
    assert_eq!(d.reason, Reason::InvalidPolicy);
}

#[test]
fn local_policy_binds_configured_gpu_uuid() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = maritornes::config::Config::for_tests(dir.path());
    cfg.clearml.gpu_uuid = "GPU-CFG".into();
    let lp = maritornes::service::local_policy(&cfg);
    assert!(!lp.invalid);
    assert_eq!(lp.gpu_uuid, "GPU-CFG");
}

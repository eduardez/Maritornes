//! Deterministic local policy evaluation for ClearML Agent availability.
//!
//! Pure function: `(LocalPolicy, store flags, Observation, now)` → `Decision`.
//! Local PAUSED always prevails; drain, allowed schedule windows, battery and
//! mandatory GPU observation are checked in a fixed order and fail closed.

use chrono::{DateTime, Datelike, Timelike, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Window {
    /// Days of week, Monday=1 .. Sunday=7 (chrono `weekday().number_from_monday()`).
    pub days: Vec<u8>,
    /// Start time, inclusive, minutes since midnight local time.
    pub start_minutes: u32,
    /// End time, exclusive, minutes since midnight local time.
    pub end_minutes: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LocalPolicy {
    /// IANA timezone for windows, e.g. "Europe/Madrid".
    pub timezone: String,
    /// Allowed local windows. Empty = no time restriction.
    #[serde(default)]
    pub windows: Vec<Window>,
    /// Block when battery percentage is below this value. None = no battery check.
    pub battery_min_percent: Option<u8>,
    /// Maximum accepted age of a GPU observation, seconds.
    pub max_observation_age_secs: i64,
    /// Local pause flag (prevails over everything).
    #[serde(default)]
    pub paused: bool,
    /// Draining: stop accepting new work.
    #[serde(default)]
    pub draining: bool,
    /// Selected GPU uuid for this node (bound from `[clearml] gpu_uuid`).
    #[serde(default)]
    pub gpu_uuid: String,
    /// Set when config policy failed to parse: fail closed, never default-open.
    #[serde(skip)]
    pub invalid: bool,
}

impl LocalPolicy {
    /// Policy used when the configured policy JSON is malformed (fail closed).
    pub fn invalid() -> Self {
        Self {
            invalid: true,
            ..Self::default()
        }
    }
}

impl Default for LocalPolicy {
    fn default() -> Self {
        Self {
            timezone: "UTC".into(),
            windows: Vec::new(),
            battery_min_percent: None,
            max_observation_age_secs: 120,
            paused: false,
            draining: false,
            gpu_uuid: String::new(),
            invalid: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Observation {
    /// GPU uuid presented by the runtime for this attempt (None = not observed).
    pub gpu_uuid: Option<String>,
    /// Timestamp of the GPU observation.
    pub observed_at: Option<DateTime<Utc>>,
    /// Battery percentage, when the device has a battery.
    pub battery_percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Reason {
    Ok,
    LocalPaused,
    Draining,
    OutsideWindow,
    BatteryLow,
    MissingObservation,
    ObservationStale,
    InvalidPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    pub allowed: bool,
    pub reason: Reason,
    pub detail: String,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Ok => "OK",
            Reason::LocalPaused => "LOCAL_PAUSED",
            Reason::Draining => "DRAINING",
            Reason::OutsideWindow => "OUTSIDE_WINDOW",
            Reason::BatteryLow => "BATTERY_LOW",
            Reason::MissingObservation => "MISSING_OBSERVATION",
            Reason::ObservationStale => "OBSERVATION_STALE",
            Reason::InvalidPolicy => "INVALID_POLICY",
        }
    }
}

impl Decision {
    fn deny(reason: Reason, detail: impl Into<String>) -> Self {
        Self {
            allowed: false,
            reason,
            detail: detail.into(),
        }
    }
    fn allow(detail: impl Into<String>) -> Self {
        Self {
            allowed: true,
            reason: Reason::Ok,
            detail: detail.into(),
        }
    }
}

/// Whether the configured local schedule is open at `now`.
/// Empty windows = always open; invalid timezone fails closed.
pub fn schedule_open(policy: &LocalPolicy, now: DateTime<Utc>) -> bool {
    if policy.windows.is_empty() {
        return true;
    }
    let Ok(tz) = policy.timezone.parse::<Tz>() else {
        return false;
    };
    let local = now.with_timezone(&tz);
    let day = local.weekday().number_from_monday() as u8;
    let minute = local.hour() * 60 + local.minute();
    policy
        .windows
        .iter()
        .any(|w| match w.start_minutes.cmp(&w.end_minutes) {
            std::cmp::Ordering::Less => {
                // Same-day window [start, end).
                w.days.contains(&day) && minute >= w.start_minutes && minute < w.end_minutes
            }
            std::cmp::Ordering::Greater => {
                // Overnight window: [start, midnight) on `day` plus
                // [midnight, end) belonging to the previous day.
                let prev = if day == 1 { 7 } else { day - 1 };
                (w.days.contains(&day) && minute >= w.start_minutes)
                    || (w.days.contains(&prev) && minute < w.end_minutes)
            }
            std::cmp::Ordering::Equal => false,
        })
}

/// Evaluate local availability for starting/supervising ClearML Agent.
///
/// Determinism: no clock, no I/O. `now` is passed in. Store flags override the
/// static config flags so `pause`/`drain` CLI state always wins.
pub fn check_availability(
    policy: &LocalPolicy,
    store_paused: bool,
    store_draining: bool,
    obs: &Observation,
    now: DateTime<Utc>,
) -> Decision {
    if store_paused || policy.paused {
        return Decision::deny(Reason::LocalPaused, "local pause is active");
    }
    if store_draining || policy.draining {
        return Decision::deny(Reason::Draining, "node is draining");
    }
    if policy.invalid {
        return Decision::deny(
            Reason::InvalidPolicy,
            "configured local policy is malformed",
        );
    }

    if !schedule_open(policy, now) {
        let local = policy
            .timezone
            .parse::<Tz>()
            .map(|tz| now.with_timezone(&tz).format("%a %H:%M").to_string())
            .unwrap_or_else(|_| "invalid timezone".into());
        return Decision::deny(
            Reason::OutsideWindow,
            format!("{local} local time is outside the allowed windows"),
        );
    }

    if let Some(min) = policy.battery_min_percent {
        match obs.battery_percent {
            None => return Decision::deny(Reason::MissingObservation, "battery level is unknown"),
            Some(p) if p < min => {
                return Decision::deny(Reason::BatteryLow, format!("battery {p}% < {min}%"))
            }
            Some(_) => {}
        }
    }

    // Mandatory observation freshness and GPU identity.
    let observed_at = match obs.observed_at {
        None => return Decision::deny(Reason::MissingObservation, "no GPU observation"),
        Some(t) => t,
    };
    let age = (now - observed_at).num_seconds();
    if age > policy.max_observation_age_secs || age < -policy.max_observation_age_secs {
        return Decision::deny(
            Reason::ObservationStale,
            format!(
                "observation age {age}s exceeds {}s",
                policy.max_observation_age_secs
            ),
        );
    }
    let observed_uuid = match obs.gpu_uuid.as_deref() {
        None => return Decision::deny(Reason::MissingObservation, "no GPU uuid observed"),
        Some(u) => u,
    };
    Decision::allow(format!("gpu {observed_uuid} observed and available"))
}

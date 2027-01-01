//! Deterministic local policy evaluation.
//!
//! Pure function: `(LocalPolicy, Option<ValidatedOffer>, Observation, now)` →
//! `Decision` with a stable reason. Local PAUSED always prevails; a mandatory
//! observation that is missing blocks execution (fail-closed).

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
    /// Maximum accepted age of an offer, seconds (also checked against expires_at).
    pub max_offer_age_secs: i64,
    /// Local pause flag (prevails over everything).
    #[serde(default)]
    pub paused: bool,
    /// Draining: finish current work, accept no new offers.
    #[serde(default)]
    pub draining: bool,
    /// Allowed image digests (sha256:...). Empty = no digest restriction.
    #[serde(default)]
    pub allowed_digests: Vec<String>,
}

impl Default for LocalPolicy {
    fn default() -> Self {
        Self {
            timezone: "UTC".into(),
            windows: Vec::new(),
            battery_min_percent: None,
            max_observation_age_secs: 120,
            max_offer_age_secs: 120,
            paused: false,
            draining: false,
            allowed_digests: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Offer {
    pub attempt_id: String,
    pub generation: i64,
    pub gpu_uuid: String,
    pub image_digest: String,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub issued_at: Option<DateTime<Utc>>,
    /// Full image reference as sent by Ventero (repo@sha256:...).
    #[serde(default)]
    pub image_ref: String,
    #[serde(default)]
    pub trust_profile: String,
    #[serde(default)]
    pub vram_gb_required: u32,
    #[serde(default)]
    pub accelerator: Option<ObligationAccelerator>,
    #[serde(default)]
    pub command: Vec<String>,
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
    OfferExpired,
    OfferStale,
    DigestNotAllowed,
    OutsideWindow,
    BatteryLow,
    MissingObservation,
    ObservationStale,
    GpuMismatch,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    pub allowed: bool,
    pub reason: Reason,
    pub detail: String,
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

/// Evaluate whether this node may accept and start `offer` now.
///
/// Determinism: no clock, no I/O. `now` is passed in. The order of checks is
/// fixed so the reported reason is stable.
pub fn evaluate(
    policy: &LocalPolicy,
    offer: Option<&Offer>,
    obs: &Observation,
    now: DateTime<Utc>,
) -> Decision {
    if policy.paused {
        return Decision::deny(Reason::LocalPaused, "local pause is active");
    }
    if policy.draining {
        return Decision::deny(Reason::Draining, "node is draining");
    }

    // Time windows.
    let tz: Tz = match policy.timezone.parse() {
        Ok(tz) => tz,
        Err(_) => return Decision::deny(Reason::OutsideWindow, "invalid timezone in policy"),
    };
    if !policy.windows.is_empty() {
        let local = now.with_timezone(&tz);
        let day = local.weekday().number_from_monday() as u8;
        let minute = local.hour() * 60 + local.minute();
        let open = policy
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
            });
        if !open {
            return Decision::deny(
                Reason::OutsideWindow,
                format!(
                    "{} local time is outside the allowed windows",
                    local.format("%a %H:%M")
                ),
            );
        }
    }

    // Battery.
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

    let offer = match offer {
        None => return Decision::deny(Reason::MissingObservation, "no offer to evaluate"),
        Some(o) => o,
    };

    if offer.expires_at <= now {
        return Decision::deny(Reason::OfferExpired, "offer already expired");
    }
    if let Some(issued) = offer.issued_at {
        let offer_age = (now - issued).num_seconds();
        if offer_age > policy.max_offer_age_secs {
            return Decision::deny(
                Reason::OfferStale,
                format!(
                    "offer age {offer_age}s exceeds {}s",
                    policy.max_offer_age_secs
                ),
            );
        }
    }
    if !policy.allowed_digests.is_empty() && !policy.allowed_digests.contains(&offer.image_digest) {
        return Decision::deny(Reason::DigestNotAllowed, "image digest not in allowed list");
    }
    if offer.gpu_uuid != observed_uuid {
        return Decision::deny(
            Reason::GpuMismatch,
            format!("offer gpu {} != observed {}", offer.gpu_uuid, observed_uuid),
        );
    }
    Decision::allow(format!(
        "offer {} generation {} accepted on gpu {}",
        offer.attempt_id, offer.generation, observed_uuid
    ))
}

/// Validate an obligation before acting on it. `profile` is the job's trust
/// profile (from the offer); `local_profile` is this node's profile.
///
/// Checks are ordered and deterministic: the first failure names the reason.
/// This covers the PR06 "verificación de oferta (digest, perfil, GPU, límites)".
pub fn validate_obligation(
    policy: &LocalPolicy,
    obligation: &Obligation,
    local_profile: &str,
) -> Decision {
    if obligation.image_digest != obligation.digest_ref
        && !obligation.digest_ref.ends_with(&obligation.image_digest)
    {
        return Decision::deny(
            Reason::DigestNotAllowed,
            "obligation digest_ref does not match image_digest",
        );
    }
    if obligation.generation < 1 {
        return Decision::deny(Reason::OfferStale, "obligation generation must be >= 1");
    }
    if obligation.trust_profile != local_profile {
        return Decision::deny(
            Reason::GpuMismatch,
            format!(
                "obligation trust profile {} != node profile {}",
                obligation.trust_profile, local_profile
            ),
        );
    }
    if obligation.vram_gb_required as i64 > obligation.accelerator.vram_mb as i64 / 1024 {
        return Decision::deny(
            Reason::MissingObservation,
            "obligation needs more VRAM than the granted accelerator has",
        );
    }
    if obligation.accelerator.uuid != obligation.gpu_uuid {
        return Decision::deny(Reason::GpuMismatch, "obligation gpu uuid mismatch");
    }
    if !policy.allowed_digests.is_empty()
        && !policy.allowed_digests.contains(&obligation.image_digest)
    {
        return Decision::deny(Reason::DigestNotAllowed, "digest not in node allowlist");
    }
    Decision::allow("obligation valid for this node")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ObligationAccelerator {
    pub uuid: String,
    pub vram_mb: u64,
}

/// Server-provided attempt obligation offered to this node (PR06).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Obligation {
    pub attempt_id: String,
    pub generation: i64,
    pub image_digest: String,
    pub digest_ref: String,
    pub trust_profile: String,
    pub gpu_uuid: String,
    pub accelerator: ObligationAccelerator,
    pub vram_gb_required: u32,
    pub expires_at: DateTime<Utc>,
}

//! Configuration for the observer and the goal supervisor.
//!
//! Defaults match `docs/08-goals-observer.md` §7. Every field has a default so
//! a host may deserialize a partial `observer` object.

use serde::{Deserialize, Serialize};

/// Observer loop and repair configuration (`observer.*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObserverConfig {
    /// When false the engine never calls the model.
    pub enabled: bool,
    /// Observer model reference (`provider/id`).
    pub model: Option<String>,
    /// Model used by `digest`/`inspect`.
    pub digest_model: Option<String>,
    /// Model offered to `repair.switch_model`; when absent the kind is rejected.
    pub escalation_model: Option<String>,
    /// Actor tick hint in milliseconds.
    pub tick_ms: u64,
    /// Minimum gap between two model calls for one root.
    pub min_interval_ms: i64,
    /// Sliding one-minute call ceiling per root.
    pub max_calls_per_min: u32,
    /// Hard input budget; rendered JSON is capped at `max_input_tokens * 4`
    /// characters.
    pub max_input_tokens: usize,
    /// Busy execution with no activity for this long is a stall.
    pub stall_seconds: i64,
    /// Repair ceiling per root per ten minutes.
    pub max_repairs_per_10min: u32,
    /// Repair ceiling per target per ten minutes.
    pub max_repairs_per_target_10min: u32,
    /// Hard cap for a nudge `message`.
    pub nudge_max_chars: usize,
    /// Nudges per target per ten minutes.
    pub max_nudges_per_target_10min: u32,
    /// Inspects per root per ten minutes.
    pub max_inspects_per_10min: u32,
    /// `compact_context` cooldown per target.
    pub compact_cooldown_ms: i64,
    /// Sliding window for repair/nudge/inspect budgets.
    pub budget_window_ms: i64,
    /// Minimum gap between `observer.unavailable` notices per root.
    pub unavailable_notice_interval_ms: i64,
    /// Hard no-progress window (seconds) required before a destructive repair
    /// (`cancel_tool`, `restart_subagent`, `compact_context`) may be accepted.
    ///
    /// `0` derives `2 × intervene_s` for a tool strip (always strictly larger
    /// than `intervene_s`); a positive value smaller than `intervene_s` still
    /// falls back to `2 × intervene_s`. For a session target with no running
    /// strip, `0` falls back to 120 s.
    pub hard_no_progress_s: i64,
    /// Optional absolute no-progress deadline (seconds) after which a
    /// destructive repair no longer requires a prior non-destructive ladder
    /// attempt. `0` disables this escape hatch: a recorded
    /// `notify`/`steer`/`requeue`/`checkpoint` attempt is then always required.
    pub hard_deadline_s: i64,
    /// How long a repair waits for the host's receipt before it is reported as
    /// unconfirmed. `0` waits forever (a host that implements
    /// [`crate::RepairExecutor`]'s contract always answers).
    ///
    /// A repair is never reported as performed because this deadline passed:
    /// the outcome is "unknown", which is published as a failure.
    pub repair_ack_timeout_ms: i64,
}

impl Default for ObserverConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            model: None,
            digest_model: None,
            escalation_model: None,
            tick_ms: 1_000,
            min_interval_ms: 2_000,
            max_calls_per_min: 12,
            max_input_tokens: 2_500,
            stall_seconds: 120,
            max_repairs_per_10min: 5,
            max_repairs_per_target_10min: 2,
            nudge_max_chars: 400,
            max_nudges_per_target_10min: 2,
            max_inspects_per_10min: 6,
            compact_cooldown_ms: 600_000,
            budget_window_ms: 600_000,
            unavailable_notice_interval_ms: 300_000,
            hard_no_progress_s: 0,
            hard_deadline_s: 0,
            repair_ack_timeout_ms: 20_000,
        }
    }
}

impl ObserverConfig {
    /// Hard no-progress window in milliseconds for a target.
    ///
    /// For a tool strip with `intervene_s`, the window is strictly larger than
    /// `intervene_s`: `0` derives `2 × intervene_s`; a positive configured
    /// value wins only when it is larger than `intervene_s`. For a session
    /// target with no running strip, `0` falls back to 120 s.
    #[must_use]
    pub fn hard_no_progress_ms(&self, intervene_s: Option<u32>) -> i64 {
        let configured = self.hard_no_progress_s.max(0).saturating_mul(1_000);
        match intervene_s {
            Some(intervene_s) => {
                let deadline_window_ms = i64::from(intervene_s).saturating_mul(1_000);
                let derived = deadline_window_ms.saturating_mul(2);
                let window = if configured > deadline_window_ms {
                    configured
                } else {
                    derived
                };
                window.max(deadline_window_ms.saturating_add(1))
            }
            None => {
                if configured > 0 {
                    configured
                } else {
                    120_000
                }
            }
        }
    }

    /// Hard deadline after which a destructive repair no longer requires a
    /// recorded non-destructive ladder attempt, in milliseconds.
    #[must_use]
    pub fn hard_deadline_ms(&self) -> Option<i64> {
        (self.hard_deadline_s > 0).then(|| self.hard_deadline_s.saturating_mul(1_000))
    }
}

/// Goal supervisor configuration (`goal.*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalConfig {
    /// When false the goal tools are not exposed by the host.
    pub enabled: bool,
    /// Round ceiling before the goal fails.
    pub max_rounds: u32,
    /// Consecutive no-progress rounds before the goal fails.
    pub max_stalls: u32,
    /// Total wait budget before a waiting goal blocks.
    pub wait_limit_minutes: u32,
}

impl Default for GoalConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_rounds: 50,
            max_stalls: 3,
            wait_limit_minutes: 30,
        }
    }
}

//! Mission-aware step-budget policy helpers and the durable mission-extension
//! event (`docs/34-mission-runtime.md` §5.4.1).
//!
//! The base `step_budget.*` policy keeps its historical extension size, count,
//! thrash/window and ceiling rules. When that policy is exhausted while the
//! active mission still has open plan nodes and the turn is making recent
//! progress (never when thrashing), the mission budget grants bounded extra
//! slices up to `mission.budget.maxAutoExtensions` and optional `maxSteps`.
//! Each grant is a durable `session.execution.mission_step_extended` row that
//! `step_grants::replay` accounts for across restarts so a resumed process never
//! grants the same slice twice.

use escape_types::payload::EventPayload;
use serde_json::Value;

/// Fallback `maxAutoExtensions` when a mission budget object omits the key
/// (matches `crate::mission::default_budget()`).
const DEFAULT_MAX_AUTO_EXTENSIONS: usize = 2;

/// Mission budget bounds that apply beyond the base `step_budget.*` policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::turn) struct MissionBudgetLimits {
    /// Maximum number of automatic mission extensions for the epoch.
    pub(in crate::turn) max_auto_extensions: usize,
    /// Optional absolute cap on the extended step budget for the epoch.
    pub(in crate::turn) max_steps: Option<usize>,
}

impl MissionBudgetLimits {
    /// Reads `maxAutoExtensions` / `maxSteps` from the mission budget JSON.
    ///
    /// A missing or malformed `maxAutoExtensions` falls back to the default
    /// mission budget value; `maxSteps` is only applied when it is a positive
    /// integer. Zero `maxAutoExtensions` disables mission extensions entirely.
    pub(in crate::turn) fn from_budget(budget: &Value) -> Self {
        let max_auto_extensions = budget
            .get("maxAutoExtensions")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(DEFAULT_MAX_AUTO_EXTENSIONS);
        let max_steps = budget
            .get("maxSteps")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|steps| *steps > 0);
        Self {
            max_auto_extensions,
            max_steps,
        }
    }
}

/// Whether a mission plan node status is non-terminal (still requires work).
pub(in crate::turn) fn plan_node_is_open(status: &str) -> bool {
    matches!(status, "pending" | "ready" | "in_progress" | "blocked")
}

/// Mission context needed to evaluate one mission extension at the cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct MissionExtensionContext {
    pub(in crate::turn) mission_id: String,
    pub(in crate::turn) limits: MissionBudgetLimits,
    /// Mission extension grants already recorded in the open execution window.
    pub(in crate::turn) recorded_mission_grants: usize,
}

/// `session.execution.mission_step_extended` — durable mission-budget grant.
///
/// Runtime-local like `session.execution.step_extended`: it records the mission
/// extension beyond the base `step_budget.*` policy. `steps` is the size of the
/// grant, `totalSteps` the cap after it, `grantIndex` the 1-based grant ordinal
/// across base and mission grants, and `reason` the policy rule. The event is
/// replayed by `turn::step_grants` on restart so the effective cap is a
/// projection of committed state and a resumed turn never double-grants.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::turn) struct SessionExecutionMissionStepExtended {
    #[serde(rename = "sessionID")]
    pub(in crate::turn) session_id: String,
    #[serde(rename = "missionID")]
    pub(in crate::turn) mission_id: String,
    pub(in crate::turn) steps: usize,
    pub(in crate::turn) total_steps: usize,
    pub(in crate::turn) grant_index: usize,
    pub(in crate::turn) reason: &'static str,
}

impl EventPayload for SessionExecutionMissionStepExtended {
    const TYPE: &'static str = "session.execution.mission_step_extended";
    const DURABLE: bool = true;
    const VERSION: u32 = 1;
}

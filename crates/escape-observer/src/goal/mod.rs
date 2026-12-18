//! The goal state machine and its judging prompt.
//!
//! The observer owns goal state; the host persists [`GoalSnapshot`] and
//! supplies it back on every tick. This module performs no I/O.

mod judge;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::input::GoalInput;

pub use judge::{apply_verdict, judge_prompt, parse_goal_verdict};

/// Goal lifecycle (`docs/08` §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// Being worked on.
    #[default]
    Active,
    /// Temporarily halted by the observer.
    Paused,
    /// Waiting on a user answer or an external event.
    Blocked,
    /// Completed with evidence.
    Done,
    /// Failed after a limit or an explicit verdict.
    Failed,
    /// Cancelled by the user.
    Cancelled,
}

impl GoalStatus {
    /// Wire name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Terminal statuses accept no further verdicts.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// Per-goal limits (mirrors [`crate::GoalConfig`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalPolicy {
    /// Round ceiling.
    pub max_rounds: u32,
    /// Consecutive no-progress rounds.
    pub max_stalls: u32,
    /// Total wait budget.
    pub wait_limit_minutes: u32,
}

impl Default for GoalPolicy {
    fn default() -> Self {
        Self {
            max_rounds: 50,
            max_stalls: 3,
            wait_limit_minutes: 30,
        }
    }
}

impl From<crate::GoalConfig> for GoalPolicy {
    fn from(config: crate::GoalConfig) -> Self {
        Self {
            max_rounds: config.max_rounds,
            max_stalls: config.max_stalls,
            wait_limit_minutes: config.wait_limit_minutes,
        }
    }
}

/// The observer's view of a goal, plus the ids that evidence may reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GoalSnapshot {
    /// Goal id (`gol_…`).
    pub id: String,
    /// One-line objective.
    pub objective: String,
    /// Criteria lines.
    pub criteria: Vec<String>,
    /// Criteria already satisfied.
    pub done: u32,
    /// Total criteria.
    pub total: u32,
    /// Lifecycle status.
    pub status: GoalStatus,
    /// Rounds judged so far.
    pub rounds: u32,
    /// Consecutive rounds without progress.
    pub stalls: u32,
    /// Evidence ids accumulated so far.
    pub evidence: Vec<String>,
    /// Scheduled re-check for a `wait` verdict.
    pub wait_until_ms: Option<i64>,
    /// First wait of the current no-progress stretch (epoch ms). The total
    /// wait budget is measured from here.
    pub wait_started_ms: Option<i64>,
    /// Last time progress was recorded (epoch ms).
    pub last_progress_ms: i64,
    /// Ids the goal may cite as evidence — recent tool-call / message ids
    /// supplied by the host on this tick. Evidence not in this list is
    /// rejected.
    pub known_ids: Vec<String>,
    /// Linked conveyor-belt jobs for the session tree, supplied by the host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<GoalJobSummary>,
    /// Unverified code mutations or unrecovered failed verification runs in the
    /// session tree; non-empty blocks `goal_done` until verified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_mutations: Vec<String>,
    /// Limits applied by [`apply_verdict`].
    pub policy: GoalPolicy,
}

/// Compact summary of a linked `escape-jobs` record shown to the goal judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct GoalJobSummary {
    /// Job id (`job_…`).
    pub id: String,
    /// Lane (`cargo:…`, `prompt`, etc.).
    pub lane: String,
    /// Command or prompt label.
    pub command: String,
    /// Lifecycle label (`queued`, `running`, `scheduled`, `succeeded`, `failed`, ...).
    pub state: String,
    /// Optional terminal exit code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<i32>,
}

impl GoalSnapshot {
    /// Compact header for the observer input document.
    #[must_use]
    pub fn to_input(&self) -> GoalInput {
        GoalInput {
            id: self.id.clone(),
            objective: self.objective.clone(),
            status: self.status.as_str().to_owned(),
            criteria: self.criteria.clone(),
            done: self.done,
            total: self.total,
        }
    }
}

/// Verdicts the goal judge may return (`done | continue | blocked | paused |
/// wait`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalVerdictKind {
    /// All criteria are satisfied by evidence.
    Done,
    /// Keep working.
    Continue,
    /// Needs a user answer or external unblock.
    Blocked,
    /// Paused by policy.
    Paused,
    /// Re-check later.
    Wait,
}

/// A parsed goal verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct GoalVerdict {
    /// Verdict kind.
    pub verdict: Option<GoalVerdictKind>,
    /// Why.
    pub reason: String,
    /// What to do next.
    pub next_step: Option<String>,
    /// Evidence ids.
    pub evidence: Vec<String>,
    /// Requested wait, minutes.
    pub wait_minutes: Option<u32>,
}

/// One recent outcome shown to the goal judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentOutcome {
    /// Tool-call or message id, usable as evidence.
    pub id: String,
    /// Tool name.
    pub tool: String,
    /// One-line result.
    pub outcome: Option<String>,
}

/// The result of applying a verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalTransition {
    /// Whether the goal was updated.
    pub applied: bool,
    /// Goal after the verdict (unchanged when `applied == false`).
    pub goal: GoalSnapshot,
    /// Human-readable explanation (a rejection reason or the winning verdict).
    pub reason: String,
}

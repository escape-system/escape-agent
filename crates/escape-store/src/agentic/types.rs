/// One row of the subagent tree view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNodeRow {
    /// Session id.
    pub id: String,
    /// Parent session, absent for a root.
    pub parent_id: Option<String>,
    /// Root of the tree this session belongs to.
    pub root_id: String,
    /// Distance from the root.
    pub depth: u32,
    /// `primary`, `subagent` or `coordinator`.
    pub role: String,
    /// Whether this session may spawn children.
    pub spawn_allowed: bool,
    /// Number of direct children recorded by the store.
    pub child_count: u32,
    /// Selected agent, falling back to `engineer`.
    pub agent: String,
    /// Compact `provider/id#variant` model reference.
    pub model: Option<String>,
    /// Derived lifecycle state; see [`crate::Store::session_node`].
    pub status: String,
    /// Why the last execution ended, when the reason is durable: the stop
    /// reason for `status == "interrupted"` (`user`, …) or the step-limit
    /// grammar (`step limit reached after N steps`) for an answered turn whose
    /// budget ran out. `None` for every other outcome.
    pub idle_reason: Option<String>,
    /// Logical peer session (`metadata.peerID`) when placed beside a caller
    /// (`spawn.attach = "peer"`) instead of beneath it.
    pub peer_id: Option<String>,
    /// Owning coordinator (`metadata.coordinatorID`) when attached to a logical
    /// parent session (`spawn.attach = "parent"`).
    pub coordinator_id: Option<String>,
}

/// A goal to start for a root session.
#[derive(Debug, Clone)]
pub struct NewGoal {
    /// Goal id (`gol_…`).
    pub id: String,
    /// Root session the goal belongs to.
    pub root_id: String,
    /// What the session tree must achieve.
    pub objective: String,
    /// Acceptance criteria.
    pub criteria: Vec<String>,
    /// Compact model reference that owns the goal.
    pub model: Option<String>,
    /// Creation time in epoch milliseconds.
    pub time_created: i64,
}

/// Fields to change on a goal. Absent fields are left untouched.
#[derive(Debug, Clone, Default)]
pub struct GoalPatch {
    /// New status (`active`, `paused`, `blocked`, `done`, `failed`, …).
    pub status: Option<String>,
    /// Completed rounds.
    pub rounds: Option<u32>,
    /// Stalled rounds.
    pub stalls: Option<u32>,
    /// Last observed progress timestamp.
    pub last_progress: Option<i64>,
    /// Evidence ids (`tool_call_id` / `message_id`).
    pub evidence: Option<Vec<String>>,
    /// Timestamp when the goal first entered observer wait state (`Some(None)` clears).
    pub wait_started_ms: Option<Option<i64>>,
    /// Timestamp until which the goal should wait before re-evaluation (`Some(None)` clears).
    pub wait_until_ms: Option<Option<i64>>,
}

/// An unsettled tool-call strip.
#[derive(Debug, Clone)]
pub struct NewObservation {
    /// Observation id (`obs_…`).
    pub id: String,
    /// Root session the strip belongs to.
    pub root_id: String,
    /// Session that issued the call.
    pub session_id: String,
    /// Provider tool-call id.
    pub tool_call_id: String,
    /// Tool name.
    pub tool: String,
    /// One sentence describing the expectation.
    pub why: String,
    /// Expected runtime in seconds.
    pub expect_s: u32,
    /// Observer intervention deadline in seconds.
    pub intervene_s: u32,
    /// Start time in epoch milliseconds.
    pub started: i64,
    /// Parent tool call for nested strips.
    pub parent_call: Option<String>,
    /// Whether the expectation was derived rather than provided.
    pub synthetic: bool,
}

/// One observer repair attempt.
#[derive(Debug, Clone)]
pub struct NewRepair {
    /// Repair id.
    pub id: String,
    /// Root session the repair belongs to.
    pub root_id: String,
    /// Target session, tool call or message.
    pub target_id: String,
    /// `retry_tool`, `cancel_tool`, `restart_subagent`, `compact_context`,
    /// `switch_model` or `repost`.
    pub kind: String,
    /// Why the observer intervened.
    pub reason: String,
    /// Hash of the repaired arguments.
    pub args_hash: String,
    /// Attempt number.
    pub attempt: u32,
    /// Creation time in epoch milliseconds.
    pub time_created: i64,
}

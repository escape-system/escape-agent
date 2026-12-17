//! Row and input types for the mission ledger (`docs/34-mission-runtime.md` §7.3).

use serde_json::Value;

/// One stored mission epoch (`mission`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionRow {
    /// Mission id (`mis_…`).
    pub id: String,
    /// Root session that owns this mission epoch.
    pub root_session_id: String,
    /// Previous mission epoch, when this is a follow-up.
    pub parent_mission_id: Option<String>,
    /// `active`, `paused`, `blocked`, `completed`, `failed` or `cancelled`.
    pub status: String,
    /// Human/model-visible objective.
    pub objective: String,
    /// Durable mission constraints.
    pub constraints: Vec<String>,
    /// Persisted capability profile JSON.
    pub capability_profile: Value,
    /// Persisted budget JSON.
    pub budget: Value,
    /// Last delivered inbox watermark, when known.
    pub inbox_watermark: Option<String>,
    /// Last emitted outbox watermark, when known.
    pub outbox_watermark: Option<String>,
    /// Creation time in epoch milliseconds.
    pub created: i64,
    /// Last mutation time in epoch milliseconds.
    pub updated: i64,
    /// Monotonic mutation counter (starts at 1).
    pub version: u32,
}

/// Input for inserting a new mission epoch and its initial ledger event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMission {
    /// Mission id (`mis_…`).
    pub id: String,
    /// Root session that owns this mission epoch.
    pub root_session_id: String,
    /// Previous mission epoch, when this is a follow-up.
    pub parent_mission_id: Option<String>,
    /// Initial mission status string.
    pub status: String,
    /// Objective text.
    pub objective: String,
    /// Constraints list.
    pub constraints: Vec<String>,
    /// Capability profile JSON.
    pub capability_profile: Value,
    /// Budget JSON.
    pub budget: Value,
    /// Creation time in epoch milliseconds.
    pub created: i64,
}

/// Patch for updating a mission row; `None` fields keep the stored value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MissionUpdate {
    /// New mission status string (validated against transitions).
    pub status: Option<String>,
    /// New objective text.
    pub objective: Option<String>,
    /// Replacement constraints.
    pub constraints: Option<Vec<String>>,
    /// Replacement capability profile JSON.
    pub capability_profile: Option<Value>,
    /// Replacement budget JSON.
    pub budget: Option<Value>,
    /// New inbox watermark.
    pub inbox_watermark: Option<String>,
    /// New outbox watermark.
    pub outbox_watermark: Option<String>,
    /// Caller-supplied update timestamp in epoch milliseconds.
    pub updated: i64,
}

/// One stored mission ledger event (`mission_event`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionEventRow {
    /// Event id (`evt_…`).
    pub id: String,
    /// Owning mission id.
    pub mission_id: String,
    /// Dense per-mission sequence number, starting at 1.
    pub seq: i64,
    /// Event creation time in epoch milliseconds.
    pub created: i64,
    /// Event kind (`mission.created`, `plan.node.upserted`, `wait.settled`, …).
    pub kind: String,
    /// Related session id, when known.
    pub session_id: Option<String>,
    /// Acting session id, when known.
    pub actor_session_id: Option<String>,
    /// Repository root, when known.
    pub repo_root: Option<String>,
    /// Snapshot digest, when known.
    pub snapshot_hash: Option<String>,
    /// Full wire/ledger payload JSON.
    pub data: Value,
}

/// Input for appending one `mission_event`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMissionEvent {
    /// Event id (`evt_…`).
    pub id: String,
    /// Event kind string.
    pub kind: String,
    /// Event creation time in epoch milliseconds.
    pub created: i64,
    /// Related session id, when known.
    pub session_id: Option<String>,
    /// Acting session id, when known.
    pub actor_session_id: Option<String>,
    /// Repository root, when known.
    pub repo_root: Option<String>,
    /// Snapshot digest, when known.
    pub snapshot_hash: Option<String>,
    /// Payload JSON.
    pub data: Value,
}

/// One stored plan node (`mission_plan_node`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanNodeRow {
    /// Plan node id (`pln_…`).
    pub id: String,
    /// Owning mission id.
    pub mission_id: String,
    /// Node title.
    pub title: String,
    /// `pending`, `ready`, `in_progress`, `blocked`, `done`, `failed` or `cancelled`.
    pub status: String,
    /// Dependency node ids (acyclic DAG).
    pub depends_on: Vec<String>,
    /// Owning child session, when delegated.
    pub owner_session_id: Option<String>,
    /// Parent plan node, when nested.
    pub parent_id: Option<String>,
    /// Creation time in epoch milliseconds.
    pub created: i64,
    /// Last update time in epoch milliseconds.
    pub updated: i64,
}

/// Input for upserting one plan node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPlanNode {
    /// Plan node id (`pln_…`).
    pub id: String,
    /// Owning mission id.
    pub mission_id: String,
    /// Node title.
    pub title: String,
    /// Status string (`pending`, `ready`, `in_progress`, …).
    pub status: String,
    /// Dependency node ids.
    pub depends_on: Vec<String>,
    /// Owning child session, when delegated.
    pub owner_session_id: Option<String>,
    /// Parent plan node, when nested.
    pub parent_id: Option<String>,
    /// Explicit creation time; defaults to the method `created` argument.
    pub created: Option<i64>,
}

/// One stored policy denial projection (`policy_denied`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDeniedRow {
    /// Event id (`evt_…`) of the `policy.denied` event.
    pub id: String,
    /// Resolved mission id, when known.
    pub mission_id: Option<String>,
    /// Session that attempted the denied action.
    pub session_id: String,
    /// Actor agent, when known.
    pub actor_agent: Option<String>,
    /// Provider tool call id, when known.
    pub tool_call_id: Option<String>,
    /// Tool name, when known.
    pub tool: Option<String>,
    /// Denied action (for example `fs.write`).
    pub action: String,
    /// Target resource.
    pub resource: String,
    /// Stable denial reason code.
    pub reason_code: String,
    /// Raw JSON encoding of the allowed alternative, when present.
    pub alternative_json: Option<String>,
    /// Policy source (for example `sandbox` or `capability_profile`).
    pub source: String,
    /// User/model-visible explanation.
    pub message: String,
    /// Creation time in epoch milliseconds.
    pub created: i64,
}

/// One idempotent side-effect claim (`mission_delivery`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissionDeliveryRow {
    /// Idempotency key (for example `resume:{mission_id}:{checkpoint_id}`).
    pub idempotency_key: String,
    /// Owning mission id.
    pub mission_id: String,
    /// `in` or `out`.
    pub direction: String,
    /// Related session id, when known.
    pub session_id: Option<String>,
    /// Referenced message/job/checkpoint id.
    pub ref_id: String,
    /// Claim time in epoch milliseconds.
    pub created: i64,
}

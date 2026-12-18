//! Durable mutation ledger event payload (`docs/34-mission-runtime.md` §4.3, §8.2).

use serde::{Deserialize, Serialize};

use super::EventPayload;

/// `mutation.recorded` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationRecorded {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "actorSessionID", skip_serializing_if = "Option::is_none")]
    pub actor_session_id: Option<String>,
    #[serde(rename = "toolCallID", skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub tool: String,
    pub action: String,
    #[serde(rename = "repoRoot")]
    pub repo_root: String,
    #[serde(rename = "snapshotHash")]
    pub snapshot_hash: String,
    pub files: Vec<String>,
    #[serde(rename = "missionID", skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

impl_event_payload!(MutationRecorded, "mutation.recorded", true, 1);

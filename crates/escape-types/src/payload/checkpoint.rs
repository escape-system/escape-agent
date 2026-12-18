//! Durable checkpoint event payload (`docs/34-mission-runtime.md` §4.4, §8.2).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::id::CheckpointId;

use super::EventPayload;

/// `checkpoint.created` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointCreated {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "checkpointID")]
    pub checkpoint_id: CheckpointId,
    #[serde(rename = "missionID", skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
    pub trigger: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    pub state: Value,
}

impl_event_payload!(CheckpointCreated, "checkpoint.created", true, 1);

//! Structured policy denial event payload (`docs/34-mission-runtime.md` §4.5, §8.2).

use serde::{Deserialize, Serialize};

use crate::policy::PolicyAlternative;

use super::EventPayload;

/// `policy.denied` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDenied {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "assistantMessageID", skip_serializing_if = "Option::is_none")]
    pub assistant_message_id: Option<String>,
    #[serde(rename = "toolCallID", skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub tool: String,
    pub action: String,
    pub resource: String,
    #[serde(rename = "reasonCode")]
    pub reason_code: String,
    pub alternative: PolicyAlternative,
    pub message: String,
    pub source: String,
    #[serde(rename = "missionID", skip_serializing_if = "Option::is_none")]
    pub mission_id: Option<String>,
}

impl_event_payload!(PolicyDenied, "policy.denied", true, 1);

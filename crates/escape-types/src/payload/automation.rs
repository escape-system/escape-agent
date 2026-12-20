//! Ephemeral SSE event payloads for Automations (`automation.updated`, `automation.fired`).

use serde::{Deserialize, Serialize};

use crate::automation::{AutomationInfo, AutomationOutcome};
use crate::id::{AutomationId, MessageId, SessionId};

use super::EventPayload;

/// Ephemeral SSE payload published whenever an automation is created, updated,
/// paused, resumed, started, settled, or deleted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationUpdated {
    /// Transition verb: `"created" | "updated" | "paused" | "resumed" | "started" | "settled" | "deleted"`.
    pub action: String,
    #[serde(rename = "automationID")]
    pub automation_id: AutomationId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub info: Option<AutomationInfo>,
}

impl_event_payload!(AutomationUpdated, "automation.updated", false, 1);

/// Ephemeral SSE payload published whenever an automation fires a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationFired {
    #[serde(rename = "automationID")]
    pub automation_id: AutomationId,
    pub name: String,
    pub outcome: AutomationOutcome,
    pub run_count: u64,
    #[serde(rename = "sessionID", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(rename = "messageID", skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(rename = "jobID", skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

impl_event_payload!(AutomationFired, "automation.fired", false, 1);

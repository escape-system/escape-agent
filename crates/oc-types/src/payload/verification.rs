//! Verification ledger event payloads (`docs/34-mission-runtime.md` §4.3.3, §8.2).

use serde::{Deserialize, Serialize};

use crate::id::VerificationId;
use crate::verification::{VerifyScope, VerifyStatus};

use super::EventPayload;

/// `verification.recorded` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRecorded {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub id: VerificationId,
    #[serde(rename = "repoRoot")]
    pub repo_root: String,
    #[serde(rename = "snapshotHash")]
    pub snapshot_hash: String,
    pub scope: VerifyScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    pub command: String,
    #[serde(rename = "recipeID", skip_serializing_if = "Option::is_none")]
    pub recipe_id: Option<String>,
    #[serde(rename = "jobID", skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(rename = "toolCallID", skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub source: String,
    pub status: VerifyStatus,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(rename = "failureSignature", skip_serializing_if = "Option::is_none")]
    pub failure_signature: Option<String>,
}

impl_event_payload!(VerificationRecorded, "verification.recorded", true, 1);

/// `verification.nudge` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationNudge {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "repoRoot")]
    pub repo_root: String,
    #[serde(rename = "snapshotHash")]
    pub snapshot_hash: String,
    #[serde(rename = "blockerKey")]
    pub blocker_key: String,
    pub count: u32,
}

impl_event_payload!(VerificationNudge, "verification.nudge", true, 1);

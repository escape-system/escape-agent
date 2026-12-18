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

/// `verification.queued` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationQueued {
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
    #[serde(rename = "recipeID", skip_serializing_if = "Option::is_none")]
    pub recipe_id: Option<String>,
    #[serde(rename = "jobID", skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

impl_event_payload!(VerificationQueued, "verification.queued", true, 1);

/// `verification.started` (durable v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationStarted {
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
    #[serde(rename = "recipeID", skip_serializing_if = "Option::is_none")]
    pub recipe_id: Option<String>,
    #[serde(rename = "jobID", skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

impl_event_payload!(VerificationStarted, "verification.started", true, 1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_progress_payloads_match_the_wire_shape() {
        let queued = VerificationQueued {
            session_id: "ses_1".to_owned(),
            id: VerificationId::from_wire("ver_01H"),
            repo_root: "/work/repo".to_owned(),
            snapshot_hash: "sha256:abc".to_owned(),
            scope: VerifyScope::Root,
            paths: None,
            recipe_id: Some("verify-unit".to_owned()),
            job_id: Some("job_1".to_owned()),
        };
        let data = queued.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_1",
                "id": "ver_01H",
                "repoRoot": "/work/repo",
                "snapshotHash": "sha256:abc",
                "scope": "root",
                "recipeID": "verify-unit",
                "jobID": "job_1"
            })
        );
        assert!(!data.to_string().contains("null"));
        let parsed: VerificationQueued = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, queued);

        let started = VerificationStarted {
            session_id: "ses_1".to_owned(),
            id: VerificationId::from_wire("ver_01H"),
            repo_root: "/work/repo".to_owned(),
            snapshot_hash: "sha256:abc".to_owned(),
            scope: VerifyScope::Paths,
            paths: Some(vec!["src/**".to_owned()]),
            recipe_id: None,
            job_id: None,
        };
        let data = started.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_1",
                "id": "ver_01H",
                "repoRoot": "/work/repo",
                "snapshotHash": "sha256:abc",
                "scope": "paths",
                "paths": ["src/**"]
            })
        );
        assert!(data.get("recipeID").is_none());
        assert!(data.get("jobID").is_none());
        let parsed: VerificationStarted = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, started);
    }
}

//! Safe deploy phase ledger payload (`docs/34-mission-runtime.md` §6.2.1, §8.2,
//! §8.4).
//!
//! `deploy.phase` is ledger-only (`durable = false`, v1): the runtime appends
//! it directly to `mission_event` alongside persisted `deploy_run` rows. The
//! ephemeral SSE event `job.deploy.phase` carries the same payload object and
//! is never persisted or replayed.

use serde::{Deserialize, Serialize};

use crate::deploy::DeployPhase;

use super::EventPayload;

/// `deploy.phase` ledger payload, also used by ephemeral `job.deploy.phase`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployPhasePayload {
    /// Deploy job id (`job_…`) and `deploy_run.id` primary key.
    #[serde(rename = "jobID")]
    pub job_id: String,
    /// Target service id from the workspace manifest.
    #[serde(rename = "serviceID")]
    pub service_id: String,
    /// Phase entered by the run.
    pub phase: DeployPhase,
    /// Failure/rollback reason, present only on failure phases.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl_event_payload!(DeployPhasePayload, "deploy.phase", false, 1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deploy_phase_payload_matches_the_wire_shape() {
        let payload = DeployPhasePayload {
            job_id: "job_deploy".to_owned(),
            service_id: "api".to_owned(),
            phase: DeployPhase::Staging,
            error: None,
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "jobID": "job_deploy",
                "serviceID": "api",
                "phase": "staging"
            })
        );
        assert!(!data.to_string().contains("null"));
        assert_eq!(
            serde_json::from_value::<DeployPhasePayload>(data).unwrap(),
            payload
        );
        assert_eq!(<DeployPhasePayload as EventPayload>::TYPE, "deploy.phase");
        const { assert!(!<DeployPhasePayload as EventPayload>::DURABLE) };
        assert_eq!(<DeployPhasePayload as EventPayload>::VERSION, 1);

        let failed = DeployPhasePayload {
            phase: DeployPhase::RollbackFailed,
            error: Some("restore rename failed".to_owned()),
            ..payload
        };
        let failed_data = failed.data();
        assert_eq!(failed_data["phase"], "rollback_failed");
        assert_eq!(failed_data["error"], "restore rename failed");
        assert_eq!(
            serde_json::from_value::<DeployPhasePayload>(failed_data).unwrap(),
            failed
        );
    }
}

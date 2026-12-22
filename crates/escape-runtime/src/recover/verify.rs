//! Boot reconciliation of in-flight verification ledger rows
//! (`docs/34-mission-runtime.md` §5.1.4).
//!
//! `JobService::restore` converts `running` jobs to `failed` with the restart
//! message before `Runtime::start` runs. A `verification_record` row that was
//! still `running` when the process died can therefore never finish on its own:
//! it is terminalized here with a deterministic restart signature so derived
//! unverified state and audits stop treating it as pending. Rows that were
//! still `queued` are left untouched for the P1 async pipeline watchers to
//! resume or requeue.

use std::collections::HashSet;

use escape_types::payload::VerificationRecorded;
use escape_types::{VerificationId, VerifyScope, VerifyStatus};
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

/// Failure signature stamped on a verification interrupted by a restart.
pub(crate) const RESTART_VERIFICATION_SIGNATURE: &str = "restart:verification_interrupted";

impl Runtime {
    /// Terminalizes `running` verification rows that survived a crash.
    pub(crate) async fn reconcile_verification_records(
        &self,
        sessions: &[Value],
    ) -> Result<(), RuntimeError> {
        let store = &self.inner.config.store;
        let jobs = self.jobs();
        let mut seen = HashSet::new();
        for session in sessions {
            let Some(session_id) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !seen.insert(session_id.to_owned()) {
                continue;
            }
            let rows = store
                .list_verifications(None, None, Some(session_id), 500)
                .await?;
            for row in rows {
                if row.status != VerifyStatus::Running.as_str() {
                    continue;
                }
                let job =
                    if let (Some(service), Some(job_id)) = (jobs.as_ref(), row.job_id.as_deref()) {
                        service.job(job_id).await
                    } else {
                        None
                    };
                if job.as_ref().is_some_and(|job| !job.state.is_terminal()) {
                    // A still-live restored job owns the row; C3 watchers will
                    // observe its terminal transition.
                    continue;
                }
                let (status, exit_code, failure_signature) = terminal_status(
                    job.as_ref().map(|job| &job.state),
                    job.as_ref().and_then(|job| job.metadata.as_ref()),
                    &row.command,
                );
                let directory = self.resolve_session_directory(&row.session_id).await;
                let payload = VerificationRecorded {
                    session_id: row.session_id.clone(),
                    id: VerificationId::from_wire(row.id.clone()),
                    repo_root: row.repo_root.clone(),
                    snapshot_hash: row.snapshot_hash.clone(),
                    scope: parse_scope(&row.scope),
                    paths: row.paths.clone(),
                    command: row.command.clone(),
                    recipe_id: row.recipe_id.clone(),
                    job_id: row.job_id.clone(),
                    tool_call_id: row.tool_call_id.clone(),
                    source: row.source.clone(),
                    status,
                    exit_code,
                    duration_ms: None,
                    failure_signature,
                };
                if let Err(error) = self.emit(&row.session_id, &directory, payload).await {
                    tracing::warn!(
                        session = %row.session_id,
                        verification = %row.id,
                        %error,
                        "failed to reconcile interrupted verification record"
                    );
                }
            }
            // `queued` rows intentionally stay for C3 async watchers/requeue.
        }
        Ok(())
    }
}

fn terminal_status(
    state: Option<&escape_jobs::JobState>,
    metadata: Option<&Value>,
    command: &str,
) -> (VerifyStatus, Option<i32>, Option<String>) {
    match state {
        Some(escape_jobs::JobState::Succeeded { exit }) => {
            if crate::turn::verify::metadata_is_degraded(metadata) {
                let short = command.split_whitespace().collect::<Vec<_>>().join(" ");
                (
                    VerifyStatus::Degraded,
                    Some(*exit),
                    Some(format!("degraded:exit={exit}:cmd={short}")),
                )
            } else {
                (VerifyStatus::Passed, Some(*exit), None)
            }
        }
        Some(escape_jobs::JobState::Failed { exit, message })
            if *exit == -1 || message.contains("interrupted by a restart") =>
        {
            (
                VerifyStatus::Cancelled,
                Some(*exit),
                Some(RESTART_VERIFICATION_SIGNATURE.to_owned()),
            )
        }
        Some(escape_jobs::JobState::Failed { exit, .. }) => (
            VerifyStatus::Failed,
            Some(*exit),
            Some(format!("{RESTART_VERIFICATION_SIGNATURE}:exit={exit}")),
        ),
        _ => (
            VerifyStatus::Cancelled,
            None,
            Some(RESTART_VERIFICATION_SIGNATURE.to_owned()),
        ),
    }
}

fn parse_scope(scope: &str) -> VerifyScope {
    match scope {
        "subtree" => VerifyScope::Subtree,
        "paths" => VerifyScope::Paths,
        _ => VerifyScope::Root,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recovery_preserves_degraded_job_outcome() {
        let state = escape_jobs::JobState::Succeeded { exit: 0 };
        let degraded = json!({ "degraded": true });
        let (status, exit, sig) = terminal_status(Some(&state), Some(&degraded), "cargo test");
        assert_eq!(status, VerifyStatus::Degraded);
        assert_eq!(exit, Some(0));
        assert_eq!(sig.as_deref(), Some("degraded:exit=0:cmd=cargo test"));

        let (ok_status, ok_exit, ok_sig) = terminal_status(Some(&state), None, "cargo test");
        assert_eq!(ok_status, VerifyStatus::Passed);
        assert_eq!(ok_exit, Some(0));
        assert_eq!(ok_sig, None);
    }
}

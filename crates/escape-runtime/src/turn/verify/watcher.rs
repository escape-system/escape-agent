//! Async verification job watcher: observes conveyor lifecycle transitions and
//! emits durable `verification.started` / `verification.recorded` events
//! (`docs/34-mission-runtime.md` §5.3.2).

use std::sync::Arc;
use std::time::Duration;

use escape_jobs::{Job, JobService, JobState};
use escape_types::payload::{VerificationRecorded, VerificationStarted};
use escape_types::{VerificationId, VerifyScope, VerifyStatus};

use crate::runtime::Runtime;

#[derive(Debug, Clone)]
pub(super) struct VerificationWatchSpec {
    pub(super) session_id: String,
    pub(super) verification_id: VerificationId,
    pub(super) repo_root: String,
    pub(super) snapshot_hash: String,
    pub(super) scope: VerifyScope,
    pub(super) paths: Option<Vec<String>>,
    pub(super) recipe_id: Option<String>,
    pub(super) job_id: String,
    pub(super) command: String,
    pub(super) timeout_ms: u64,
    pub(super) started_emitted: bool,
}

/// Default watcher timeout when persisted metadata omits `timeoutMs`.
pub(super) const DEFAULT_TIMEOUT_MS: u64 = escape_types::DEFAULT_RECIPE_TIMEOUT_MS;

impl Runtime {
    fn begin_verification_watch(&self, verification_id: &str) -> bool {
        self.inner
            .verification_watchers
            .lock()
            .expect("verification watchers")
            .insert(verification_id.to_owned())
    }

    fn end_verification_watch(&self, verification_id: &str) {
        self.inner
            .verification_watchers
            .lock()
            .expect("verification watchers")
            .remove(verification_id);
    }

    pub(super) fn spawn_verification_watcher(
        &self,
        spec: VerificationWatchSpec,
        jobs: Arc<JobService>,
    ) {
        if !self.begin_verification_watch(spec.verification_id.as_str()) {
            return;
        }
        let runtime = self.clone();
        tokio::spawn(async move {
            runtime.run_verification_watcher(spec.clone(), jobs).await;
            runtime.end_verification_watch(spec.verification_id.as_str());
        });
    }

    async fn run_verification_watcher(&self, spec: VerificationWatchSpec, jobs: Arc<JobService>) {
        let mut watch = match jobs.watch(&spec.job_id).await {
            Ok(watch) => watch,
            Err(error) => {
                tracing::warn!(
                    session = %spec.session_id,
                    verification = %spec.verification_id.as_str(),
                    job = %spec.job_id,
                    %error,
                    "failed to watch verification job; recording degraded terminal outcome"
                );
                self.emit_verification_recorded(
                    &spec,
                    VerifyStatus::Degraded,
                    None,
                    None,
                    Some(format!("watch_error:{error}")),
                )
                .await;
                return;
            }
        };
        let mut started = spec.started_emitted;
        let mut started_at: Option<tokio::time::Instant> = None;
        let mut deadline: Option<tokio::time::Instant> = None;
        loop {
            let job = watch.current().clone();
            if !started && job.started_ms.is_some() && job_may_have_started(&job.state) {
                self.emit_verification_started(&spec).await;
                started = true;
            }
            if let Some(outcome) = terminal_outcome(&job, &spec.command) {
                self.emit_verification_recorded(
                    &spec,
                    outcome.status,
                    outcome.exit_code,
                    outcome.duration_ms,
                    outcome.failure_signature,
                )
                .await;
                return;
            }
            if matches!(job.state, JobState::Running) && deadline.is_none() {
                let now = tokio::time::Instant::now();
                started_at = Some(now);
                deadline = Some(now + Duration::from_millis(spec.timeout_ms.max(1)));
            }
            let waited = match deadline {
                Some(at) => {
                    tokio::select! {
                        changed = watch.changed() => Some(changed),
                        () = tokio::time::sleep_until(at) => None,
                    }
                }
                None => Some(watch.changed().await),
            };
            match waited {
                Some(Some(_)) => {}
                Some(None) => {
                    if let Some(final_job) = jobs.job(&spec.job_id).await
                        && let Some(outcome) = terminal_outcome(&final_job, &spec.command)
                    {
                        self.emit_verification_recorded(
                            &spec,
                            outcome.status,
                            outcome.exit_code,
                            outcome.duration_ms,
                            outcome.failure_signature,
                        )
                        .await;
                    } else {
                        let duration_ms = started_at.map(|started_at| {
                            u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
                        });
                        tracing::warn!(
                            session = %spec.session_id,
                            verification = %spec.verification_id.as_str(),
                            job = %spec.job_id,
                            "verification job disappeared mid-watch; recording degraded outcome"
                        );
                        self.emit_verification_recorded(
                            &spec,
                            VerifyStatus::Degraded,
                            None,
                            duration_ms,
                            Some(format!(
                                "job_evicted:{}",
                                failure_signature(VerifyStatus::Degraded, None, &spec.command)
                            )),
                        )
                        .await;
                    }
                    return;
                }
                None => {
                    let current = watch.current().clone();
                    let _ = jobs.cancel(&current.id).await;
                    let duration_ms = started_at.map(|started_at| {
                        u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
                    });
                    self.emit_verification_recorded(
                        &spec,
                        VerifyStatus::Timeout,
                        None,
                        duration_ms,
                        Some(failure_signature(
                            VerifyStatus::Timeout,
                            None,
                            &spec.command,
                        )),
                    )
                    .await;
                    return;
                }
            }
        }
    }

    async fn emit_verification_started(&self, spec: &VerificationWatchSpec) {
        let directory = self.resolve_session_directory(&spec.session_id).await;
        let payload = VerificationStarted {
            session_id: spec.session_id.clone(),
            id: spec.verification_id.clone(),
            repo_root: spec.repo_root.clone(),
            snapshot_hash: spec.snapshot_hash.clone(),
            scope: spec.scope,
            paths: spec.paths.clone(),
            recipe_id: spec.recipe_id.clone(),
            job_id: Some(spec.job_id.clone()),
        };
        if let Err(error) = self.emit(&spec.session_id, &directory, payload).await {
            tracing::warn!(
                session = %spec.session_id,
                verification = %spec.verification_id.as_str(),
                %error,
                "failed to emit verification.started"
            );
        }
    }

    pub(super) async fn emit_verification_recorded(
        &self,
        spec: &VerificationWatchSpec,
        status: VerifyStatus,
        exit_code: Option<i32>,
        duration_ms: Option<u64>,
        failure_signature: Option<String>,
    ) {
        let directory = self.resolve_session_directory(&spec.session_id).await;
        let payload = VerificationRecorded {
            session_id: spec.session_id.clone(),
            id: spec.verification_id.clone(),
            repo_root: spec.repo_root.clone(),
            snapshot_hash: spec.snapshot_hash.clone(),
            scope: spec.scope,
            paths: spec.paths.clone(),
            command: spec.command.clone(),
            recipe_id: spec.recipe_id.clone(),
            job_id: Some(spec.job_id.clone()),
            tool_call_id: None,
            source: "recipe".to_owned(),
            status,
            exit_code,
            duration_ms,
            failure_signature,
        };
        if let Err(error) = self.emit(&spec.session_id, &directory, payload).await {
            tracing::warn!(
                session = %spec.session_id,
                verification = %spec.verification_id.as_str(),
                %error,
                "failed to emit verification.recorded"
            );
        }
    }
}

fn job_may_have_started(state: &JobState) -> bool {
    matches!(
        state,
        JobState::Running | JobState::Succeeded { .. } | JobState::Failed { .. }
    )
}

struct TerminalOutcome {
    status: VerifyStatus,
    exit_code: Option<i32>,
    duration_ms: Option<u64>,
    failure_signature: Option<String>,
}

fn terminal_outcome(job: &Job, command: &str) -> Option<TerminalOutcome> {
    let duration_ms = job
        .started_ms
        .zip(job.finished_ms)
        .and_then(|(started, finished)| {
            u64::try_from(finished.saturating_sub(started).max(0)).ok()
        });
    let (status, exit_code) = match &job.state {
        JobState::Succeeded { exit } => {
            let status = if super::recipe::metadata_is_degraded(job.metadata.as_ref()) {
                VerifyStatus::Degraded
            } else {
                VerifyStatus::Passed
            };
            (status, Some(*exit))
        }
        JobState::Failed { exit, message } => {
            if message.contains("interrupted by a restart") {
                return Some(TerminalOutcome {
                    status: VerifyStatus::Cancelled,
                    exit_code: Some(*exit),
                    duration_ms,
                    failure_signature: Some("restart:verification_interrupted".to_owned()),
                });
            }
            let lowered = message.to_ascii_lowercase();
            let status = if lowered.contains("timed out") || lowered.contains("timeout") {
                VerifyStatus::Timeout
            } else {
                VerifyStatus::Failed
            };
            (status, Some(*exit))
        }
        JobState::Cancelled | JobState::Merged { .. } => (VerifyStatus::Cancelled, None),
        _ => return None,
    };
    let failure_signature =
        (status != VerifyStatus::Passed).then(|| failure_signature(status, exit_code, command));
    Some(TerminalOutcome {
        status,
        exit_code,
        duration_ms,
        failure_signature,
    })
}

fn failure_signature(status: VerifyStatus, exit: Option<i32>, command: &str) -> String {
    let short = command.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{}:exit={}:cmd={}",
        status.as_str(),
        exit.map_or_else(|| "none".to_owned(), |code| code.to_string()),
        short
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use escape_jobs::JobKind;
    use serde_json::json;

    #[test]
    fn degraded_job_metadata_never_maps_to_passed() {
        let mut job = Job {
            id: "job_1".to_owned(),
            kind: JobKind::Command,
            lane: "cargo:test".to_owned(),
            command: "cargo test".to_owned(),
            cwd: std::path::PathBuf::from("."),
            priority: 0,
            owner_session: None,
            notify_session_id: None,
            notify_on_finish: false,
            subscribers: Vec::new(),
            prompt: None,
            reason: None,
            label: None,
            tree_rev: None,
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 0,
            queued_ms: 1,
            started_ms: Some(2),
            finished_ms: Some(12),
            output_path: None,
            metadata: Some(json!({ "verification": { "status": "degraded" } })),
            state: JobState::Succeeded { exit: 0 },
        };
        let degraded = terminal_outcome(&job, "cargo test").expect("outcome");
        assert_eq!(degraded.status, VerifyStatus::Degraded);
        assert_eq!(
            degraded.failure_signature.as_deref(),
            Some("degraded:exit=0:cmd=cargo test")
        );

        job.metadata = None;
        let passed = terminal_outcome(&job, "cargo test").expect("outcome");
        assert_eq!(passed.status, VerifyStatus::Passed);
        assert_eq!(passed.failure_signature, None);
    }
}

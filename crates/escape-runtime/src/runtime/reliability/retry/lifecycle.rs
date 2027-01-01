use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use escape_jobs::{Job, JobKind, JobScheduleSpec, JobState, NewJob};
use escape_types::payload::{SessionRetryScheduled, SessionStatusUpdated};
use escape_types::{
    InterruptReason, MessageId, SessionIdle, SessionStatus, StructuredError, now_millis,
};
use serde_json::{Map, Value, json};

use super::{PendingRetry, PendingRetryView};
use crate::Runtime;

const MAX_TURN_AUTO_RETRIES: u32 = 4;
const AUTO_RETRY_BACKOFF_MS: [u64; 4] = [10_000, 25_000, 60_000, 120_000];
const MAX_AUTO_RETRY_AFTER_MS: i64 = 10 * 60_000;
const AUTO_RETRY_LABEL: &str = "runtime:auto_retry";
const AUTO_RETRY_JOB_LANE: &str = "prompt";
/// Grace period after a `JobKind::Prompt` retry job transitions to `Succeeded`
/// while `prompt_due` enqueues `msg_{job_id}_{run}` and the actor picks it up.
const RETRY_DISPATCH_GRACE_MS: i64 = 15_000;

impl Runtime {
    /// Marks a scheduled auto-retry as now executing its turn so the waiting
    /// timer no longer keeps `retries` live while preserving `attempt` for
    /// backoff escalation if this attempt fails before making step progress.
    pub(crate) fn mark_retry_attempt_executing(&self, session_id: &str) {
        let mut state = self.inner.reliability.lock().expect("reliability state");
        if let Some(existing) = state.retries.get_mut(session_id) {
            existing.job_id = None;
            existing.dispatched_at = None;
        }
    }

    /// Clears all in-memory retry tracking for `session_id`.
    pub(crate) fn clear_retry_state(&self, session_id: &str) {
        let mut state = self.inner.reliability.lock().expect("reliability state");
        state.retries.remove(session_id);
    }

    /// Resets the consecutive transient auto-retry streak once a step makes progress.
    pub(crate) fn note_step_progress_clear_retry(&self, session_id: &str) {
        let mut state = self.inner.reliability.lock().expect("reliability state");
        if let Some(existing) = state.retries.get(session_id)
            && existing.job_id.is_none()
        {
            state.retries.remove(session_id);
        }
    }

    /// Cancels any pending scheduled retry job for `session_id`, returning whether one existed.
    pub async fn cancel_session_retry(&self, session_id: &str) -> bool {
        self.cancel_pending_retry(session_id).await.is_some()
    }

    /// Cancels any pending scheduled retry job for `session_id`.
    pub(crate) async fn cancel_pending_retry(&self, session_id: &str) -> Option<PendingRetry> {
        let removed = {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            state.retries.remove(session_id)
        };
        if let Some(ref pending) = removed
            && let Some(ref job_id) = pending.job_id
            && let Some(jobs) = self.jobs()
        {
            let _ = jobs.cancel(job_id).await;
            self.persist_retry_job(&jobs, job_id).await;
            self.inner.roster_wake.notify_waiters();
        }
        removed
    }

    /// Cancels `job_id` and cleans up any matching `runtime:auto_retry` state:
    /// clears `reliability.retries`, clears `session_v2.idle_reason = "retry"`,
    /// and emits `SessionStatus::Idle` when the session actor is idle.
    pub async fn cancel_job_with_retry_cleanup(
        &self,
        job_id: &str,
    ) -> Result<bool, escape_jobs::JobError> {
        let Some(jobs) = self.jobs() else {
            return Ok(false);
        };
        let existing_job = jobs.job(job_id).await;
        let is_auto_retry = existing_job
            .as_ref()
            .is_some_and(|job| job.label.as_deref() == Some(AUTO_RETRY_LABEL));
        let job_target = existing_job.as_ref().and_then(|job| {
            job.notify_session_id
                .clone()
                .or_else(|| job.owner_session.clone())
        });
        let cancelled = jobs.cancel(job_id).await?;
        let mut cleared_sessions: Vec<String> = {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            let matches: Vec<String> = state
                .retries
                .iter()
                .filter(|(_, pending)| pending.job_id.as_deref() == Some(job_id))
                .map(|(sid, _)| sid.clone())
                .collect();
            for sid in &matches {
                state.retries.remove(sid);
            }
            matches
        };
        if is_auto_retry
            && let Some(sid) = job_target
            && !cleared_sessions.contains(&sid)
        {
            cleared_sessions.push(sid);
        }
        if is_auto_retry || !cleared_sessions.is_empty() {
            self.persist_retry_job(&jobs, job_id).await;
            for sid in &cleared_sessions {
                if self.is_actor_running(sid) {
                    continue;
                }
                let has_retry_reason = self
                    .inner
                    .config
                    .store
                    .session_node(sid)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|node| node.idle_reason.as_deref() == Some("retry"));
                if !has_retry_reason {
                    continue;
                }
                let directory = self.resolve_session_directory(sid).await;
                if let Err(error) = self
                    .inner
                    .config
                    .store
                    .mark_session_idle_with_reason(sid, now_millis(), "interrupted", Some("user"))
                    .await
                {
                    tracing::warn!(session = %sid, %error, "failed to clear retry idle_reason");
                }
                if let Err(error) = self
                    .emit(
                        sid,
                        &directory,
                        SessionStatusUpdated {
                            session_id: Runtime::session_id(sid),
                            status: SessionStatus::Idle,
                        },
                    )
                    .await
                {
                    tracing::warn!(session = %sid, %error, "failed to emit idle status after retry job cancel");
                }
            }
            self.inner.roster_wake.notify_waiters();
        }
        Ok(cancelled)
    }

    /// Returns true if `session_id` currently has a non-terminal scheduled
    /// `runtime:auto_retry` job waiting to resume it, or a `Succeeded` retry
    /// prompt job still within its dispatch grace window before execution begins.
    pub(crate) async fn has_pending_retry(&self, session_id: &str) -> bool {
        let (job_id, recorded_dispatched_at) = {
            let state = self.inner.reliability.lock().expect("reliability state");
            match state.retries.get(session_id) {
                Some(pending) => (pending.job_id.clone(), pending.dispatched_at),
                None => return false,
            }
        };
        let Some(job_id) = job_id else {
            return false;
        };
        let job = if let Some(jobs) = self.jobs() {
            jobs.job(&job_id).await
        } else {
            None
        };
        let still_waiting = match job {
            Some(job) if !job.state.is_terminal() => true,
            Some(job) if matches!(job.state, JobState::Succeeded { .. }) => {
                let now = now_millis();
                let dispatched_at =
                    recorded_dispatched_at.unwrap_or_else(|| job.finished_ms.unwrap_or(now));
                {
                    let mut state = self.inner.reliability.lock().expect("reliability state");
                    if let Some(pending) = state.retries.get_mut(session_id)
                        && pending.job_id.as_deref() == Some(job_id.as_str())
                        && pending.dispatched_at.is_none()
                    {
                        pending.dispatched_at = Some(dispatched_at);
                    }
                }
                let run = job.run_count.max(1);
                let inbox_id = format!("msg_{job_id}_{run}");
                let in_inbox = self
                    .inner
                    .config
                    .store
                    .list_inbox(session_id)
                    .await
                    .is_ok_and(|items| {
                        items
                            .iter()
                            .any(|item| item.get("id").and_then(Value::as_str) == Some(&inbox_id))
                    });
                in_inbox || now.saturating_sub(dispatched_at) < RETRY_DISPATCH_GRACE_MS
            }
            _ => false,
        };
        if !still_waiting {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            if state
                .retries
                .get(session_id)
                .and_then(|pending| pending.job_id.as_deref())
                == Some(job_id.as_str())
            {
                state.retries.remove(session_id);
            }
        }
        still_waiting
    }

    /// Cancels pending retries across the target `sessions` list when an interrupt
    /// occurs, publishing `SessionExecutionInterrupted` + `Idle` for idle retrying
    /// sessions when `reason == InterruptReason::User`.
    pub(crate) async fn cancel_pending_retries_for_sessions(
        &self,
        sessions: &[String],
        reason: InterruptReason,
    ) -> bool {
        let mut cancelled_any = false;
        for id in sessions {
            let actor_running = self.is_actor_running(id);
            if let Some(pending) = self.cancel_pending_retry(id).await
                && pending.job_id.is_some()
            {
                cancelled_any = true;
                if !actor_running && reason == InterruptReason::User {
                    let directory = self.resolve_session_directory(id).await;
                    let _ = self
                        .inner
                        .config
                        .store
                        .mark_session_idle_with_reason(
                            id,
                            now_millis(),
                            "interrupted",
                            Some("user"),
                        )
                        .await;
                    let _ = self
                        .emit(
                            id,
                            &directory,
                            escape_types::payload::SessionExecutionInterrupted {
                                session_id: Runtime::session_id(id),
                                reason,
                            },
                        )
                        .await;
                    let _ = self
                        .emit(
                            id,
                            &directory,
                            SessionStatusUpdated {
                                session_id: Runtime::session_id(id),
                                status: SessionStatus::Idle,
                            },
                        )
                        .await;
                    let _ = self
                        .emit(
                            id,
                            &directory,
                            SessionIdle {
                                session_id: Runtime::session_id(id),
                            },
                        )
                        .await;
                }
            }
        }
        if cancelled_any {
            self.inner.roster_wake.notify_waiters();
        }
        cancelled_any
    }

    #[allow(dead_code)]
    pub(crate) async fn cancel_tree_pending_retries(
        &self,
        session_id: &str,
        reason: InterruptReason,
    ) -> bool {
        let root_id = self.session_root_id(session_id).await;
        let mut targets = vec![session_id.to_owned()];
        for id in self.collect_tree_session_ids(&root_id).await {
            if !targets.contains(&id) {
                targets.push(id);
            }
        }
        self.cancel_pending_retries_for_sessions(&targets, reason)
            .await
    }
}

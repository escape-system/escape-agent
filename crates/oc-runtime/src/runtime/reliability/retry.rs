use std::path::PathBuf;

use oc_jobs::{JobKind, JobScheduleSpec, NewJob};
use oc_types::payload::{SessionRetryScheduled, SessionStatusUpdated};
use oc_types::{
    InterruptReason, MessageId, SessionIdle, SessionStatus, StructuredError, now_millis,
};
use serde_json::Value;

use super::{PendingRetry, PendingRetryView};
use crate::Runtime;

const MAX_TURN_AUTO_RETRIES: u32 = 4;
const AUTO_RETRY_BACKOFF_MS: [u64; 4] = [10_000, 25_000, 60_000, 120_000];

impl Runtime {
    /// Marks a scheduled auto-retry as now executing its turn so the waiting
    /// timer no longer keeps `retries` live while preserving `attempt` for
    /// backoff escalation if this attempt fails before making step progress.
    pub(crate) fn mark_retry_attempt_executing(&self, session_id: &str) {
        let mut state = self.inner.reliability.lock().expect("reliability state");
        if let Some(existing) = state.retries.get_mut(session_id) {
            existing.job_id = None;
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
            self.inner.roster_wake.notify_waiters();
        }
        removed
    }

    /// Returns true if `session_id` currently has a non-terminal scheduled
    /// `runtime:auto_retry` job waiting to resume it.
    pub(crate) async fn has_pending_retry(&self, session_id: &str) -> bool {
        let job_id = {
            let state = self.inner.reliability.lock().expect("reliability state");
            state
                .retries
                .get(session_id)
                .and_then(|pending| pending.job_id.clone())
        };
        let Some(job_id) = job_id else {
            return false;
        };
        let still_waiting = if let Some(jobs) = self.jobs() {
            jobs.job(&job_id)
                .await
                .is_some_and(|job| !job.state.is_terminal())
        } else {
            false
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
                            oc_types::payload::SessionExecutionInterrupted {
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

    /// Schedules a durable delayed `JobKind::Prompt` wakeup when a transient
    /// provider error (`503`/`429`/transport/empty stream) exhausts in-step retries.
    pub(crate) async fn maybe_schedule_transient_retry(
        &self,
        session_id: &str,
        directory: &str,
        error: &StructuredError,
    ) -> Option<PendingRetryView> {
        let jobs = self.jobs()?;
        if !is_recoverable_transient_error(error) {
            return None;
        }
        let assistant_msg_id = self.latest_assistant_message_id(session_id).await?;
        let now = now_millis();
        let attempt = {
            let state = self.inner.reliability.lock().expect("reliability state");
            state
                .retries
                .get(session_id)
                .map_or(1, |prev| prev.attempt.saturating_add(1))
        };
        if attempt > MAX_TURN_AUTO_RETRIES {
            return None;
        }

        let delay_ms = error.retry_after_ms.map_or_else(
            || {
                let idx = usize::try_from(attempt.saturating_sub(1))
                    .unwrap_or(0)
                    .min(AUTO_RETRY_BACKOFF_MS.len() - 1);
                AUTO_RETRY_BACKOFF_MS[idx]
            },
            |ms| u64::try_from(ms.clamp(2_000, 180_000)).unwrap_or(10_000),
        );
        let at_ms = now.saturating_add(i64::try_from(delay_ms).unwrap_or(10_000));
        let short_err: String = error.message.trim().chars().take(160).collect();

        let job_id = jobs
            .enqueue(
                "prompt".to_owned(),
                NewJob {
                    kind: JobKind::Prompt,
                    command: String::new(),
                    cwd: PathBuf::from(directory),
                    priority: 50,
                    owner_session: Some(session_id.to_owned()),
                    notify_session_id: Some(session_id.to_owned()),
                    notify_on_finish: false,
                    prompt: Some(format!(
                        "[Auto-Retry #{attempt}/{MAX_TURN_AUTO_RETRIES}] Transient provider failure ({short_err}) recovered. Continue from your exact current state and verify before finishing."
                    )),
                    reason: Some(format!("Auto-retry #{attempt} after {short_err}")),
                    label: Some("runtime:auto_retry".to_owned()),
                    tree_rev: None,
                    depends_on: Vec::new(),
                    hold: false,
                    schedule: Some(JobScheduleSpec {
                        delay_ms: Some(delay_ms),
                        ..JobScheduleSpec::default()
                    }),
                },
            )
            .await
            .ok()?;

        self.record_and_emit_retry(
            session_id,
            directory,
            assistant_msg_id,
            job_id,
            attempt,
            now,
            at_ms,
            error,
        )
        .await;

        Some(PendingRetryView {
            session_id: session_id.to_owned(),
            attempt,
            at_ms,
            message: error.message.clone(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_and_emit_retry(
        &self,
        session_id: &str,
        directory: &str,
        assistant_msg_id: MessageId,
        job_id: String,
        attempt: u32,
        now: i64,
        at_ms: i64,
        error: &StructuredError,
    ) {
        {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            state.retries.insert(
                session_id.to_owned(),
                PendingRetry {
                    attempt,
                    job_id: Some(job_id),
                    at_ms,
                    message: error.message.clone(),
                },
            );
        }

        let _ = self
            .inner
            .config
            .store
            .mark_session_idle_with_reason(session_id, now, "interrupted", Some("retry"))
            .await;

        let _ = self
            .emit(
                session_id,
                directory,
                SessionRetryScheduled {
                    session_id: Runtime::session_id(session_id),
                    assistant_message_id: assistant_msg_id,
                    attempt,
                    at: at_ms,
                    error: error.clone(),
                },
            )
            .await;
        let _ = self
            .emit(
                session_id,
                directory,
                SessionStatusUpdated {
                    session_id: Runtime::session_id(session_id),
                    status: SessionStatus::Retry {
                        attempt,
                        message: error.message.clone(),
                        action: None,
                        next: at_ms,
                    },
                },
            )
            .await;
    }

    async fn latest_assistant_message_id(&self, session_id: &str) -> Option<MessageId> {
        let page = self
            .inner
            .config
            .store
            .list_messages(oc_store::MessageQuery {
                session_id: session_id.to_owned(),
                limit: 10,
                order: oc_store::Order::Desc,
                cursor: None,
                kind: None,
            })
            .await
            .ok()?;
        page.items.into_iter().find_map(|msg| {
            (msg.get("type").and_then(Value::as_str) == Some("assistant"))
                .then(|| {
                    msg.get("id")
                        .and_then(Value::as_str)
                        .map(MessageId::from_wire)
                })
                .flatten()
        })
    }
}

fn is_recoverable_transient_error(error: &StructuredError) -> bool {
    if matches!(error.status, Some(408 | 425 | 429 | 500 | 502 | 503 | 504)) {
        return true;
    }
    if error
        .status
        .is_some_and(|s| matches!(s, 400..=404 | 413 | 422))
    {
        return false;
    }
    let kind = error.kind.to_ascii_lowercase();
    if matches!(
        kind.as_str(),
        "autherror"
            | "quotaerror"
            | "policyblockederror"
            | "invalidrequesterror"
            | "contextlengtherror"
            | "messageabortederror"
            | "configerror"
            | "agentnotfounderror"
            | "modelnotfounderror"
            | "notfounderror"
    ) {
        return false;
    }
    let msg = error.message.to_ascii_lowercase();
    if msg.contains("quota")
        || msg.contains("insufficient_quota")
        || msg.contains("invalid api key")
        || msg.contains("unauthorized")
        || msg.contains("context length")
    {
        return false;
    }
    kind.contains("transport")
        || kind.contains("ratelimit")
        || msg.contains("http 503")
        || msg.contains("http 502")
        || msg.contains("http 504")
        || msg.contains("http 429")
        || msg.contains("503 service")
        || (msg.contains("unavailable")
            && !msg.contains("modelunavailable")
            && error.status.is_none_or(|s| s >= 500 || s == 429))
        || msg.contains("overloaded")
        || msg.contains("rate limit")
        || msg.contains("rate_limit")
        || msg.contains("stream closed")
        || msg.contains("connection reset")
        || msg.contains("timed out")
        || msg.contains("empty response")
}

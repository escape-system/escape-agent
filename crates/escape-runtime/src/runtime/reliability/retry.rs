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

    /// Schedules a durable delayed `JobKind::Prompt` wakeup when a transient
    /// provider error (`503`/`429`/transport/empty stream) exhausts in-step retries.
    ///
    /// Durability: the job is enqueued with retry metadata (`attempt`, timing,
    /// error, model, idempotency key) via [`escape_jobs::JobService::enqueue_with_metadata`],
    /// its snapshot is persisted synchronously to the store so a kill -9 during
    /// backoff still restores it, and the per-failure idempotency key
    /// `retry:{session_id}:{attempt}:{assistant_message_id}` is claimed in
    /// `mission_delivery` before enqueueing so neither races nor restarts can
    /// schedule a duplicate job.
    #[allow(clippy::too_many_lines)]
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
        let (assistant_msg_id, assistant_model) = self.latest_assistant_message(session_id).await?;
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
            |ms| {
                let max_wait = u64::try_from(MAX_AUTO_RETRY_AFTER_MS).unwrap_or(600_000);
                // Add a small 1s cushion for cooldown expiry so the resumed turn
                // does not wake up a millisecond before the key pool clears.
                let padded = if error.kind.eq_ignore_ascii_case("cooldownerror") {
                    ms.saturating_add(1_000)
                } else {
                    ms
                };
                u64::try_from(padded.clamp(2_000, i64::try_from(max_wait).unwrap_or(600_000)))
                    .unwrap_or(10_000)
            },
        );
        let at_ms = now.saturating_add(i64::try_from(delay_ms).unwrap_or(10_000));
        let short_err: String = error.message.trim().chars().take(160).collect();
        let idempotency_key = format!("retry:{session_id}:{attempt}:{}", assistant_msg_id.as_str());
        let mission_id = self.retry_mission_id(session_id).await;
        if let Some(claim_mission) = mission_id.as_deref() {
            let claim = self
                .inner
                .config
                .store
                .claim_delivery(
                    &idempotency_key,
                    claim_mission,
                    "out",
                    Some(session_id),
                    assistant_msg_id.as_str(),
                    now,
                )
                .await;
            match claim {
                Ok(true) => {}
                Ok(false) => {
                    if let Some(existing) = self.find_live_retry_job(&jobs, session_id).await {
                        let info = RetryJobInfo::from_job(&existing).unwrap_or(RetryJobInfo {
                            attempt,
                            at_ms,
                            message: error.message.clone(),
                        });
                        let pending = PendingRetry {
                            attempt: info.attempt,
                            job_id: Some(existing.id.clone()),
                            at_ms: info.at_ms,
                            message: info.message.clone(),
                            dispatched_at: None,
                        };
                        self.inner
                            .reliability
                            .lock()
                            .expect("reliability state")
                            .retries
                            .insert(session_id.to_owned(), pending);
                        return Some(PendingRetryView {
                            session_id: session_id.to_owned(),
                            attempt: info.attempt,
                            at_ms: info.at_ms,
                            message: info.message,
                        });
                    }
                    tracing::warn!(
                        session = %session_id,
                        attempt,
                        key = %idempotency_key,
                        "retry delivery already claimed with no live job; skipping duplicate schedule"
                    );
                    return None;
                }
                Err(error) => {
                    tracing::warn!(
                        session = %session_id,
                        %error,
                        "failed to claim retry delivery key; scheduling without durable claim"
                    );
                }
            }
        }

        // At most one pending retry job per session: cancel any stale live one
        // (for example a restored job the resumed turn raced past).
        let stale_jobs = self.live_retry_jobs(&jobs, session_id).await;
        for stale_job in stale_jobs {
            if let Err(error) = jobs.cancel(&stale_job.id).await {
                tracing::warn!(
                    session = %session_id,
                    job = %stale_job.id,
                    %error,
                    "failed to cancel stale auto_retry job"
                );
            } else {
                self.persist_retry_job(&jobs, &stale_job.id).await;
            }
        }

        let model_value = match assistant_model {
            Some(model) => Some(model),
            None => self.session_model_value(session_id).await,
        };
        let metadata = retry_job_metadata(&RetryMetadataInput {
            attempt,
            session_id,
            assistant_msg_id: &assistant_msg_id,
            now,
            at_ms,
            delay_ms,
            error,
            model: model_value.as_ref(),
            idempotency_key: &idempotency_key,
            mission_id: mission_id.as_deref(),
        });
        let result = jobs
            .enqueue_with_metadata(
                AUTO_RETRY_JOB_LANE.to_owned(),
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
                    label: Some(AUTO_RETRY_LABEL.to_owned()),
                    tree_rev: None,
                    depends_on: Vec::new(),
                    hold: false,
                    schedule: Some(JobScheduleSpec {
                        delay_ms: Some(delay_ms),
                        ..JobScheduleSpec::default()
                    }),
                },
                metadata,
            )
            .await;
        let job_id = match result {
            Ok(result) => result.id,
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    attempt,
                    %error,
                    "failed to enqueue auto_retry job"
                );
                return None;
            }
        };
        self.persist_retry_job(&jobs, &job_id).await;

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

    /// Resolves (or lazily creates) the active mission that owns retry delivery
    /// claims for `session_id`'s root.
    async fn retry_mission_id(&self, session_id: &str) -> Option<String> {
        match self.active_mission(session_id).await {
            Ok(Some(mission)) => Some(mission.id),
            Ok(None) => match self.ensure_active_mission(session_id, None).await {
                Ok(mission) => Some(mission.id),
                Err(error) => {
                    tracing::warn!(
                        session = %session_id,
                        %error,
                        "failed to ensure mission for retry claim"
                    );
                    None
                }
            },
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    %error,
                    "failed to resolve mission for retry claim"
                );
                None
            }
        }
    }

    async fn find_live_retry_job(
        &self,
        jobs: &escape_jobs::JobService,
        session_id: &str,
    ) -> Option<Job> {
        live_retry_jobs(jobs, session_id)
            .await
            .into_iter()
            .max_by_key(|job| RetryJobInfo::from_job(job).map_or(0, |info| info.attempt))
    }

    async fn live_retry_jobs(&self, jobs: &escape_jobs::JobService, session_id: &str) -> Vec<Job> {
        live_retry_jobs(jobs, session_id).await
    }

    /// Synchronously persists the current job snapshot so a kill -9 cannot lose
    /// the durable retry state to an asynchronous host event bridge.
    async fn persist_retry_job(&self, jobs: &escape_jobs::JobService, job_id: &str) {
        let Some(job) = jobs.job(job_id).await else {
            return;
        };
        let Ok(value) = serde_json::to_value(&job) else {
            return;
        };
        if let Err(error) = self.inner.config.store.save_job(&value).await {
            tracing::warn!(job = %job_id, %error, "failed to persist retry job snapshot");
        }
    }

    /// Rehydrates in-memory `PendingRetry` state from durable `runtime:auto_retry`
    /// jobs restored by [`escape_jobs::JobService::restore`]. Runs after `JobService`
    /// restore on boot (`recover/boot.rs`).
    ///
    /// * Non-terminal retry jobs restore `attempt`, `job_id`, `at_ms` and
    ///   `message` from job metadata (with a legacy reason-parser fallback).
    /// * Jobs whose deterministic wakeup message (`msg_{job_id}_{run}`) already
    ///   exists in the transcript or inbox are treated as consumed: the stale
    ///   restored job is cancelled and no pending state is rehydrated.
    /// * Duplicate pending retry jobs for one session keep the highest attempt
    ///   and cancel the rest.
    pub(crate) async fn restore_pending_retries(&self) {
        let Some(jobs) = self.jobs() else {
            return;
        };
        let all = jobs.jobs(None, true).await;
        let mut restored: HashMap<String, PendingRetry> = HashMap::new();
        let mut cancel_jobs: Vec<(String, String, &'static str)> = Vec::new();
        for job in &all {
            if job.kind != JobKind::Prompt || job.label.as_deref() != Some(AUTO_RETRY_LABEL) {
                continue;
            }
            let Some(session) = job
                .notify_session_id
                .clone()
                .or_else(|| job.owner_session.clone())
            else {
                continue;
            };
            if job.state.is_terminal() {
                continue;
            }
            let Some(info) = RetryJobInfo::from_job(job) else {
                tracing::warn!(
                    job = %job.id,
                    "auto_retry job has unreadable metadata/reason; skipping restore"
                );
                continue;
            };
            if self.retry_job_consumed(job, &session).await {
                cancel_jobs.push((session, job.id.clone(), "already fired before restart"));
                continue;
            }
            let candidate = PendingRetry {
                attempt: info.attempt,
                job_id: Some(job.id.clone()),
                at_ms: info.at_ms,
                message: info.message,
                dispatched_at: None,
            };
            match restored.get(&session) {
                Some(existing)
                    if existing.attempt > candidate.attempt
                        || (existing.attempt == candidate.attempt
                            && existing.at_ms <= candidate.at_ms) =>
                {
                    cancel_jobs.push((session, job.id.clone(), "duplicate pending retry"));
                }
                Some(existing) => {
                    if let Some(old_id) = existing.job_id.clone() {
                        cancel_jobs.push((session.clone(), old_id, "superseded pending retry"));
                    }
                    restored.insert(session, candidate);
                }
                None => {
                    restored.insert(session, candidate);
                }
            }
        }
        let mut cancelled_ids = HashSet::new();
        for (session, job_id, reason) in cancel_jobs {
            tracing::warn!(
                session = %session,
                job = %job_id,
                reason,
                "cancelling restored auto_retry job"
            );
            cancelled_ids.insert(job_id.clone());
            if jobs.cancel(&job_id).await.is_ok() {
                self.persist_retry_job(&jobs, &job_id).await;
            }
        }
        let active_ids: HashSet<String> = all
            .iter()
            .filter(|job| !job.state.is_terminal() && !cancelled_ids.contains(&job.id))
            .map(|job| job.id.clone())
            .collect();
        let mut state = self.inner.reliability.lock().expect("reliability state");
        state.retries.retain(|_, pending| {
            pending
                .job_id
                .as_deref()
                .is_none_or(|id| active_ids.contains(id))
        });
        for (session, pending) in restored {
            let keep_executing = state.retries.get(&session).is_some_and(|existing| {
                existing.job_id.is_none() && existing.attempt >= pending.attempt
            });
            if !keep_executing {
                state.retries.insert(session, pending);
            }
        }
    }

    async fn retry_job_consumed(&self, job: &Job, session: &str) -> bool {
        let run = job.run_count.max(1);
        let synthetic_id = format!("msg_{}_{run}", job.id);
        if matches!(
            self.inner
                .config
                .store
                .get_message(session, &synthetic_id)
                .await,
            Ok(Some(_))
        ) {
            return true;
        }
        self.inner
            .config
            .store
            .list_inbox(session)
            .await
            .is_ok_and(|items| {
                items.iter().any(|item| {
                    item.get("id").and_then(Value::as_str) == Some(synthetic_id.as_str())
                })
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
                    dispatched_at: None,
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

    async fn latest_assistant_message(
        &self,
        session_id: &str,
    ) -> Option<(MessageId, Option<Value>)> {
        let page = self
            .inner
            .config
            .store
            .list_messages(escape_store::MessageQuery {
                session_id: session_id.to_owned(),
                limit: 10,
                order: escape_store::Order::Desc,
                cursor: None,
                kind: None,
            })
            .await
            .ok()?;
        page.items.into_iter().find_map(|msg| {
            if msg.get("type").and_then(Value::as_str) != Some("assistant") {
                return None;
            }
            let id = msg
                .get("id")
                .and_then(Value::as_str)
                .map(MessageId::from_wire)?;
            let model = msg.get("model").cloned().filter(|value| !value.is_null());
            Some((id, model))
        })
    }

    async fn session_model_value(&self, session_id: &str) -> Option<Value> {
        self.inner
            .config
            .store
            .get_session(session_id)
            .await
            .ok()
            .flatten()
            .and_then(|row| row.get("model").cloned())
            .filter(|value| !value.is_null())
    }
}

#[derive(Debug, Clone)]
struct RetryJobInfo {
    attempt: u32,
    at_ms: i64,
    message: String,
}

impl RetryJobInfo {
    fn from_job(job: &Job) -> Option<Self> {
        if let Some(meta) = job.metadata.as_ref().and_then(|value| value.get("retry")) {
            let attempt = meta
                .get("attempt")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|attempt| *attempt >= 1)?;
            let at_ms = meta
                .get("atMs")
                .and_then(Value::as_i64)
                .or(match job.state {
                    JobState::Scheduled { run_at_ms } => Some(run_at_ms),
                    _ => None,
                })
                .unwrap_or(job.queued_ms);
            let message = meta
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| {
                    meta.get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                })
                .unwrap_or_default()
                .to_owned();
            return Some(Self {
                attempt,
                at_ms,
                message,
            });
        }
        let reason = job.reason.as_deref()?;
        let rest = reason.strip_prefix("Auto-retry #")?;
        let (attempt_str, remainder) = rest.split_once(' ').unwrap_or((rest, ""));
        let attempt: u32 = attempt_str.parse().ok().filter(|attempt| *attempt >= 1)?;
        let message = remainder
            .strip_prefix("after ")
            .unwrap_or(remainder)
            .trim()
            .to_owned();
        let at_ms = match job.state {
            JobState::Scheduled { run_at_ms } => run_at_ms,
            _ => job.queued_ms,
        };
        Some(Self {
            attempt,
            at_ms,
            message,
        })
    }
}

#[derive(Clone, Copy)]
struct RetryMetadataInput<'a> {
    attempt: u32,
    session_id: &'a str,
    assistant_msg_id: &'a MessageId,
    now: i64,
    at_ms: i64,
    delay_ms: u64,
    error: &'a StructuredError,
    model: Option<&'a Value>,
    idempotency_key: &'a str,
    mission_id: Option<&'a str>,
}

fn retry_job_metadata(input: &RetryMetadataInput<'_>) -> Value {
    let RetryMetadataInput {
        attempt,
        session_id,
        assistant_msg_id,
        now,
        at_ms,
        delay_ms,
        error,
        model,
        idempotency_key,
        mission_id,
    } = *input;
    let mut retry = Map::new();
    retry.insert("attempt".to_owned(), json!(attempt));
    retry.insert("maxAttempts".to_owned(), json!(MAX_TURN_AUTO_RETRIES));
    retry.insert("scheduledAt".to_owned(), json!(now));
    retry.insert("atMs".to_owned(), json!(at_ms));
    retry.insert("delayMs".to_owned(), json!(delay_ms));
    retry.insert("sessionID".to_owned(), json!(session_id));
    retry.insert(
        "assistantMessageID".to_owned(),
        json!(assistant_msg_id.as_str()),
    );
    retry.insert("message".to_owned(), json!(error.message));
    retry.insert(
        "error".to_owned(),
        serde_json::to_value(error)
            .unwrap_or_else(|_| json!({ "type": error.kind, "message": error.message })),
    );
    retry.insert("idempotencyKey".to_owned(), json!(idempotency_key));
    if let Some(model) = model {
        retry.insert("model".to_owned(), model.clone());
    }
    if let Some(mission_id) = mission_id {
        retry.insert("missionID".to_owned(), json!(mission_id));
    }
    json!({ "retry": Value::Object(retry) })
}

async fn live_retry_jobs(jobs: &escape_jobs::JobService, session_id: &str) -> Vec<Job> {
    jobs.jobs(None, true)
        .await
        .into_iter()
        .filter(|job| {
            job.kind == JobKind::Prompt
                && job.label.as_deref() == Some(AUTO_RETRY_LABEL)
                && !job.state.is_terminal()
                && (job.notify_session_id.as_deref() == Some(session_id)
                    || job.owner_session.as_deref() == Some(session_id))
        })
        .collect()
}

fn is_recoverable_transient_error(error: &StructuredError) -> bool {
    let kind = error.kind.to_ascii_lowercase();
    if kind == "cooldownerror" {
        return error
            .retry_after_ms
            .is_none_or(|ms| ms <= MAX_AUTO_RETRY_AFTER_MS);
    }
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
        || msg.contains("gousagelimiterror")
        || msg.contains("usage limit reached")
        || msg.contains("invalid api key")
        || msg.contains("unauthorized")
        || msg.contains("context length")
    {
        return false;
    }
    if error
        .retry_after_ms
        .is_some_and(|ms| ms > MAX_AUTO_RETRY_AFTER_MS)
    {
        return false;
    }
    if matches!(error.status, Some(408 | 425 | 429 | 500 | 502 | 503 | 504)) {
        return true;
    }
    if error
        .status
        .is_some_and(|s| matches!(s, 400..=404 | 413 | 422))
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
        || msg.contains("routed stream failed")
        || msg.contains("stream failed")
        || msg.contains("upstream stream")
        || msg.contains("upstream error")
        || msg.contains("upstream request failed")
        || msg.contains("connection reset")
        || msg.contains("timed out")
        || msg.contains("empty response")
}

#[cfg(test)]
mod tests {
    use super::is_recoverable_transient_error;
    use escape_types::StructuredError;

    #[test]
    fn monthly_usage_limit_429_is_not_auto_retried() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: r#"provider returned HTTP 429: {"error":{"type":"GoUsageLimitError","message":"OpenCode Go usage limit reached (monthly, resets in 2d 23h)."}}"#.to_owned(),
            status: Some(429),
            retry_after_ms: Some(257_525_000),
            response: None,
        };
        assert!(!is_recoverable_transient_error(&err));
    }

    #[test]
    fn long_retry_after_429_is_not_clamped_into_futile_retry() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "rate limited".to_owned(),
            status: Some(429),
            retry_after_ms: Some(3_600_000),
            response: None,
        };
        assert!(!is_recoverable_transient_error(&err));
    }

    #[test]
    fn short_rate_limit_429_remains_recoverable() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "rate limited".to_owned(),
            status: Some(429),
            retry_after_ms: Some(120_000),
            response: None,
        };
        assert!(is_recoverable_transient_error(&err));
    }

    #[test]
    fn quota_429_is_not_auto_retried() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "HTTP 429 insufficient_quota".to_owned(),
            status: Some(429),
            retry_after_ms: None,
            response: None,
        };
        assert!(!is_recoverable_transient_error(&err));
    }

    #[test]
    fn cooldown_and_routed_stream_errors_are_auto_retried_within_cap() {
        let cooling = StructuredError {
            kind: "CooldownError".to_owned(),
            message: "all configured credentials for `malibu` are currently cooling down (quota; retry in 277s)".to_owned(),
            status: None,
            response: None,
            retry_after_ms: Some(277_000),
        };
        assert!(is_recoverable_transient_error(&cooling));

        let too_long = StructuredError {
            retry_after_ms: Some(900_000),
            ..cooling
        };
        assert!(!is_recoverable_transient_error(&too_long));

        let routed = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "api_error: Routed stream failed".to_owned(),
            status: None,
            response: None,
            retry_after_ms: None,
        };
        assert!(is_recoverable_transient_error(&routed));
    }
}

//! Runtime reliability helpers:
//! - Session-tree code mutation vs verification tracking (`Goal` ↔ `oc-jobs`)
//! - Recoverable `503`/`429`/transport delayed auto-retry via `JobService`
//! - Auto-reopen of terminal/blocked goals on follow-up user prompts
//! - Bounded boot crash recovery auto-resume

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use oc_jobs::{JobKind, JobScheduleSpec, JobState, NewJob};
use oc_observer::{GoalJobSummary, HostFlag};
use oc_store::GoalPatch;
use oc_types::payload::{SessionRetryScheduled, SessionStatusUpdated};
use oc_types::{
    EventEnvelope, EventLocation, GoalId, InterruptReason, MessageId, SessionIdle, SessionStatus,
    StructuredError, now_millis,
};
use serde_json::{Value, json};

use crate::Runtime;
use crate::turn::verify;

const MAX_TURN_AUTO_RETRIES: u32 = 4;
const AUTO_RETRY_BACKOFF_MS: [u64; 4] = [10_000, 25_000, 60_000, 120_000];
const MAX_BOOT_RECOVERY_RESUMES: usize = 3;

#[derive(Debug, Default)]
pub(crate) struct ReliabilityState {
    mutations: HashMap<String, TreeMutationState>,
    retries: HashMap<String, PendingRetry>,
}

#[derive(Debug, Default)]
struct TreeMutationState {
    unverified_files: BTreeSet<String>,
    failed_verifications: Vec<String>,
    last_mutation_ms: i64,
    last_verified_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingRetry {
    pub(crate) attempt: u32,
    pub(crate) job_id: Option<String>,
    pub(crate) at_ms: i64,
    pub(crate) message: String,
}

#[derive(Debug, Clone)]
pub struct PendingRetryView {
    pub session_id: String,
    pub attempt: u32,
    pub at_ms: i64,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct TreeRuntimeSnapshot {
    pub busy_sessions: Vec<String>,
    pub waiting_user: bool,
    pub retries: Vec<PendingRetryView>,
    pub jobs: Vec<GoalJobSummary>,
}

impl Runtime {
    /// Resolves the root session id for `session_id`, falling back to `session_id`.
    pub(crate) async fn session_root_id(&self, session_id: &str) -> String {
        self.inner
            .config
            .store
            .session_node(session_id)
            .await
            .ok()
            .flatten()
            .map_or_else(|| session_id.to_owned(), |node| node.root_id)
    }

    /// Collects `root_id` and every descendant or peer coordinator in its tree.
    pub(crate) async fn collect_tree_session_ids(&self, root_id: &str) -> Vec<String> {
        let store = &self.inner.config.store;
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();
        let mut queue = VecDeque::from([root_id.to_owned()]);
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            ordered.push(id.clone());
            if let Ok(peers) = store.peers(&id).await {
                for peer in peers {
                    if !seen.contains(&peer.id) {
                        queue.push_back(peer.id);
                    }
                }
            }
            if let Ok(children) = store.children(&id).await {
                for child in children {
                    if !seen.contains(&child.id) {
                        queue.push_back(child.id);
                    }
                }
            }
        }
        ordered
    }

    /// Records modified code files anywhere in `session_id`'s tree.
    pub(crate) async fn record_session_mutation(&self, session_id: &str, files: &[String]) {
        if files.is_empty() {
            return;
        }
        let root_id = self.session_root_id(session_id).await;
        self.record_tree_mutation(&root_id, files);
    }

    /// Records modified code files against `root_id`.
    pub fn record_tree_mutation(&self, root_id: &str, files: &[String]) {
        let code_files: Vec<String> = files
            .iter()
            .filter(|p| verify::is_code_file(p))
            .cloned()
            .collect();
        if code_files.is_empty() {
            return;
        }
        let now = now_millis();
        let mut state = self.inner.reliability.lock().expect("reliability state");
        let entry = state.mutations.entry(root_id.to_owned()).or_default();
        for file in code_files {
            entry.unverified_files.insert(file);
        }
        entry.last_mutation_ms = entry.last_mutation_ms.max(now);
    }

    /// Records a verification run (passing or failing) for `session_id`'s tree.
    pub(crate) async fn record_session_verification(
        &self,
        session_id: &str,
        command: &str,
        ok: bool,
        exit: Option<i32>,
    ) {
        let root_id = self.session_root_id(session_id).await;
        self.record_tree_verification(&root_id, command, ok, exit);
    }

    /// Records a verification run against `root_id`.
    pub fn record_tree_verification(
        &self,
        root_id: &str,
        command: &str,
        ok: bool,
        exit: Option<i32>,
    ) {
        if !verify::is_verification_command(command) {
            return;
        }
        let now = now_millis();
        let mut state = self.inner.reliability.lock().expect("reliability state");
        let entry = state.mutations.entry(root_id.to_owned()).or_default();
        if ok {
            entry.last_verified_ms = entry.last_verified_ms.max(now);
            entry.unverified_files.clear();
            entry.failed_verifications.clear();
        } else {
            let short_cmd: String = command.trim().chars().take(90).collect();
            let exit_label = exit.map_or_else(|| "err".to_owned(), |c| c.to_string());
            let label = format!("failed verification `{short_cmd}` (exit={exit_label})");
            entry.failed_verifications.retain(|x| x != &label);
            entry.failed_verifications.push(label);
            if entry.failed_verifications.len() > 5 {
                let drop_count = entry.failed_verifications.len() - 5;
                entry.failed_verifications.drain(0..drop_count);
            }
        }
    }

    /// Returns unverified files / unrecovered failed verification items for `session_id`'s tree.
    pub(crate) async fn tree_unverified_items_for_session(&self, session_id: &str) -> Vec<String> {
        let root_id = self.session_root_id(session_id).await;
        self.collect_tree_goal_linkage(&root_id).await.1
    }

    /// Joins in-memory tree mutation state with persisted/live `oc-jobs` verification state.
    pub async fn collect_tree_goal_linkage(
        &self,
        root_id: &str,
    ) -> (Vec<GoalJobSummary>, Vec<String>) {
        let tree_ids: HashSet<String> = self
            .collect_tree_session_ids(root_id)
            .await
            .into_iter()
            .collect();

        let tree_jobs = if let Some(jobs) = self.jobs() {
            jobs.jobs(None, true)
                .await
                .into_iter()
                .filter(|job| {
                    job.owner_session
                        .as_deref()
                        .is_some_and(|s| tree_ids.contains(s))
                        || job
                            .notify_session_id
                            .as_deref()
                            .is_some_and(|s| tree_ids.contains(s))
                        || job.subscribers.iter().any(|s| tree_ids.contains(s))
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };

        let mut latest_ok_job_ms = 0i64;
        for job in &tree_jobs {
            if job.kind == JobKind::Command
                && verify::is_verification_command(&job.command)
                && matches!(job.state, JobState::Succeeded { exit: 0 })
            {
                let finished = job.finished_ms.unwrap_or(job.queued_ms);
                latest_ok_job_ms = latest_ok_job_ms.max(finished);
            }
        }

        let mut state = self.inner.reliability.lock().expect("reliability state");
        let entry = state.mutations.entry(root_id.to_owned()).or_default();
        if latest_ok_job_ms > entry.last_mutation_ms && latest_ok_job_ms > entry.last_verified_ms {
            entry.last_verified_ms = latest_ok_job_ms;
            entry.unverified_files.clear();
            entry.failed_verifications.clear();
        }
        let newest_pass_ms = entry.last_verified_ms.max(latest_ok_job_ms);

        let mut unverified: Vec<String> = entry.unverified_files.iter().cloned().collect();
        for fail in &entry.failed_verifications {
            if !unverified.contains(fail) {
                unverified.push(fail.clone());
            }
        }
        drop(state);

        for job in &tree_jobs {
            if job.kind == JobKind::Command
                && verify::is_verification_command(&job.command)
                && let JobState::Failed { exit, .. } = job.state
            {
                let finished = job.finished_ms.unwrap_or(job.queued_ms);
                if finished >= newest_pass_ms {
                    let short_cmd: String = job.command.trim().chars().take(90).collect();
                    let label = format!("failed job `{}` `{short_cmd}` (exit={exit})", job.id);
                    if !unverified.contains(&label) {
                        unverified.push(label);
                    }
                }
            }
        }

        let mut sorted_jobs = tree_jobs;
        sorted_jobs.sort_by_key(|job| std::cmp::Reverse(job.queued_ms));
        let summaries = sorted_jobs
            .into_iter()
            .filter(|j| !matches!(j.state, JobState::Merged { .. }))
            .take(16)
            .map(|job| {
                let (state_label, exit) = match &job.state {
                    JobState::Succeeded { exit } | JobState::Failed { exit, .. } => {
                        (job.state.label().to_owned(), Some(*exit))
                    }
                    _ => (job.state.label().to_owned(), None),
                };
                let cmd = if job.command.is_empty() {
                    job.label.unwrap_or_else(|| job.kind.label().to_owned())
                } else {
                    job.command
                };
                GoalJobSummary {
                    id: job.id,
                    lane: job.lane,
                    command: cmd,
                    state: state_label,
                    exit,
                }
            })
            .collect();

        (summaries, unverified)
    }

    /// Returns true if any peer coordinator, child session, active watcher,
    /// permission prompt, or scheduled retry in the session's tree is active.
    pub async fn is_tree_busy(&self, session_id: &str) -> bool {
        let root_id = self.session_root_id(session_id).await;
        !self
            .tree_runtime_snapshot(&root_id)
            .await
            .busy_sessions
            .is_empty()
    }

    /// Returns whether another session in `root_id`'s tree besides `session_id`
    /// is currently running (actors or subagent watchers).
    pub(crate) async fn has_active_tree_delegates(&self, session_id: &str) -> bool {
        let root_id = self.session_root_id(session_id).await;
        let tree_ids = self.collect_tree_session_ids(&root_id).await;
        let running_watcher = {
            let sub = self.inner.subagents.lock().expect("subagent state");
            sub.active_watchers.keys().any(|(parent, child)| {
                parent == session_id || child != session_id && tree_ids.contains(child)
            })
        };
        if running_watcher {
            return true;
        }
        tree_ids
            .iter()
            .any(|id| id != session_id && self.is_actor_running(id))
    }

    /// Live runtime activity summary for `root_id` and its entire session tree.
    pub async fn tree_runtime_snapshot(&self, root_id: &str) -> TreeRuntimeSnapshot {
        let tree_ids = self.collect_tree_session_ids(root_id).await;
        let tree_set: HashSet<String> = tree_ids.iter().cloned().collect();
        let mut busy_set: BTreeSet<String> = BTreeSet::new();

        for id in &tree_ids {
            if self.is_actor_running(id) {
                busy_set.insert(id.clone());
            }
        }

        let mut retries = Vec::new();
        let mut stale_retry_sessions = Vec::new();
        {
            let candidates: Vec<(String, u32, Option<String>, i64, String)> = {
                let state = self.inner.reliability.lock().expect("reliability state");
                tree_ids
                    .iter()
                    .filter_map(|id| {
                        state.retries.get(id).and_then(|pending| {
                            pending.job_id.as_ref().map(|jid| {
                                (
                                    id.clone(),
                                    pending.attempt,
                                    Some(jid.clone()),
                                    pending.at_ms,
                                    pending.message.clone(),
                                )
                            })
                        })
                    })
                    .collect()
            };
            for (id, attempt, job_id, at_ms, message) in candidates {
                let mut still_waiting = true;
                if let (Some(jobs), Some(jid)) = (self.jobs(), job_id.as_deref())
                    && let Some(job) = jobs.job(jid).await
                    && job.state.is_terminal()
                {
                    still_waiting = false;
                }
                if still_waiting {
                    busy_set.insert(id.clone());
                    retries.push(PendingRetryView {
                        session_id: id,
                        attempt,
                        at_ms,
                        message,
                    });
                } else {
                    stale_retry_sessions.push(id);
                }
            }
        }
        if !stale_retry_sessions.is_empty() {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            for id in stale_retry_sessions {
                state.retries.remove(&id);
            }
        }

        let waiting_perms = {
            let perms = self
                .inner
                .pending_permissions
                .lock()
                .expect("pending permissions");
            tree_ids
                .iter()
                .any(|id| perms.get(id).copied().unwrap_or(0) > 0)
        };
        let goal_blocked = self
            .inner
            .config
            .store
            .get_goal(root_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|g| g.get("status").and_then(Value::as_str) == Some("blocked"));

        let (jobs, _) = self.collect_tree_goal_linkage(root_id).await;
        let _ = tree_set;

        TreeRuntimeSnapshot {
            busy_sessions: busy_set.into_iter().collect(),
            waiting_user: waiting_perms || goal_blocked,
            retries,
            jobs,
        }
    }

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

    /// Re-opens blocked/paused goals (or terminal goals on follow-up prompts) and
    /// clears `user_stopped` + stale scheduled retries when a user prompts.
    pub async fn prepare_goal_for_user_prompt(&self, session_id: &str, text: &str) {
        let _ = self.cancel_pending_retry(session_id).await;
        let root_id = self.session_root_id(session_id).await;
        if let Some(observer) = self.observer() {
            observer.note_host_event(&root_id, HostFlag::ExecutionStarted);
        }

        let store = &self.inner.config.store;
        let Ok(Some(goal)) = store.get_goal(&root_id).await else {
            return;
        };
        let status = goal
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active");
        let Some(goal_id) = goal.get("id").and_then(Value::as_str).map(str::to_owned) else {
            return;
        };
        let now = now_millis();

        if matches!(status, "blocked" | "paused") {
            if let Ok(Some(updated)) = store
                .update_goal(
                    &goal_id,
                    GoalPatch {
                        status: Some("active".to_owned()),
                        stalls: Some(0),
                        last_progress: Some(now),
                        ..GoalPatch::default()
                    },
                )
                .await
            {
                self.publish_goal_updated(
                    &root_id,
                    &goal_id,
                    "active",
                    "user follow-up resumed goal",
                    updated,
                )
                .await;
            }
            return;
        }

        if matches!(status, "done" | "failed" | "cancelled") {
            let unverified = self.collect_tree_goal_linkage(&root_id).await.1;
            if is_continuation_prompt(text) || !unverified.is_empty() {
                let objective = goal
                    .get("objective")
                    .and_then(Value::as_str)
                    .unwrap_or("Continue task")
                    .to_owned();
                let criteria = goal
                    .get("criteria")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let model = goal.get("model").and_then(Value::as_str).map(str::to_owned);
                let new_id = GoalId::new().into_inner();
                if let Ok(created) = store
                    .set_goal(oc_store::NewGoal {
                        id: new_id.clone(),
                        root_id: root_id.clone(),
                        objective,
                        criteria,
                        model,
                        time_created: now,
                    })
                    .await
                {
                    self.publish_goal_updated(
                        &root_id,
                        &new_id,
                        "active",
                        "reopened for follow-up continuation",
                        created,
                    )
                    .await;
                }
            }
        }
    }

    /// Schedules bounded post-restart resume prompts for interrupted active-goal
    /// trees (skipped for `idle_reason == "user"` or when no `JobService` exists).
    pub(crate) async fn schedule_boot_recovery_resumes(
        &self,
        interrupted_sessions: Vec<(String, Option<String>)>,
    ) {
        let Some(jobs) = self.jobs() else {
            return;
        };
        if interrupted_sessions.is_empty() {
            return;
        }
        let existing_jobs = jobs.jobs(None, true).await;
        let mut scheduled_roots = HashSet::new();

        for (sid, idle_reason) in interrupted_sessions {
            if matches!(
                idle_reason.as_deref(),
                Some("user" | "superseded" | "inactivity")
            ) {
                continue;
            }
            let root_id = self.session_root_id(&sid).await;
            if !scheduled_roots.insert(root_id.clone()) {
                continue;
            }
            self.enqueue_boot_resume_for_root(&jobs, &existing_jobs, &sid, &root_id)
                .await;
        }
    }

    async fn enqueue_boot_resume_for_root(
        &self,
        jobs: &oc_jobs::JobService,
        existing_jobs: &[oc_jobs::Job],
        sid: &str,
        root_id: &str,
    ) {
        let store = &self.inner.config.store;
        let Ok(Some(root_row)) = store.get_session(root_id).await else {
            return;
        };
        if root_row
            .pointer("/time/archived")
            .is_some_and(|v| !v.is_null())
            || root_row.get("idleReason").and_then(Value::as_str) == Some("user")
        {
            return;
        }
        let Ok(Some(goal)) = store.get_goal(root_id).await else {
            return;
        };
        if goal.get("status").and_then(Value::as_str) != Some("active") {
            return;
        }
        let goal_id = goal
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let has_live_wakeup = existing_jobs.iter().any(|j| {
            !j.state.is_terminal()
                && matches!(
                    j.label.as_deref(),
                    Some("runtime:recovery_resume" | "runtime:auto_retry")
                )
                && (j.notify_session_id.as_deref() == Some(root_id)
                    || j.notify_session_id.as_deref() == Some(sid))
        });
        if has_live_wakeup {
            return;
        }
        if self.is_actor_running(root_id)
            || self
                .next_deliverable(root_id)
                .await
                .ok()
                .flatten()
                .is_some()
        {
            return;
        }
        let recent_resumes = existing_jobs
            .iter()
            .filter(|j| {
                j.label.as_deref() == Some("runtime:recovery_resume")
                    && j.notify_session_id.as_deref() == Some(root_id)
                    && j.reason.as_deref().is_some_and(|r| r.contains(&goal_id))
            })
            .count();
        if recent_resumes >= MAX_BOOT_RECOVERY_RESUMES {
            let _ = store
                .update_goal(
                    &goal_id,
                    GoalPatch {
                        status: Some("blocked".to_owned()),
                        ..GoalPatch::default()
                    },
                )
                .await;
            return;
        }
        let directory = self.resolve_session_directory(root_id).await;
        let _ = jobs
            .enqueue(
                "prompt".to_owned(),
                NewJob {
                    kind: JobKind::Prompt,
                    command: String::new(),
                    cwd: PathBuf::from(directory),
                    priority: 100,
                    owner_session: Some(root_id.to_owned()),
                    notify_session_id: Some(root_id.to_owned()),
                    notify_on_finish: false,
                    prompt: Some(
                        "[Server Restart Recovery] Process restarted while this goal was active. Check workspace state, active jobs (`job`), and any subagents (children interrupted by restart need clean continuation or re-dispatch), then continue until verified completion."
                            .to_owned(),
                    ),
                    reason: Some(format!("Boot auto-resume for goal {goal_id}")),
                    label: Some("runtime:recovery_resume".to_owned()),
                    tree_rev: None,
                    depends_on: Vec::new(),
                    hold: false,
                    schedule: Some(JobScheduleSpec {
                        delay_ms: Some(1_500),
                        ..JobScheduleSpec::default()
                    }),
                },
            )
            .await;
    }

    /// Triggers an immediate observer goal evaluation when a session settles cleanly
    /// while an active goal remains open without running delegates or `waiting_user`.
    pub(crate) fn spawn_post_settle_goal_check(&self, session_id: &str) {
        let Some(_) = self.observer() else {
            return;
        };
        let runtime = self.clone();
        let session = session_id.to_owned();
        tokio::spawn(async move {
            let root_id = runtime.session_root_id(&session).await;
            if session != root_id {
                // Wait for any active watcher on `session` to finish delivering its
                // result to `root_id` (or wake on shutdown) instead of relying on
                // a single `yield_now` race.
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
                loop {
                    let watcher_active = runtime
                        .inner
                        .subagents
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .active_watchers
                        .keys()
                        .any(|(_, child)| child == &session);
                    if !watcher_active || tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::select! {
                        biased;
                        () = runtime.inner.shutdown.cancelled() => return,
                        () = runtime.inner.roster_wake.notified() => {}
                        () = tokio::time::sleep_until(deadline) => break,
                    }
                }
                if runtime
                    .next_deliverable(&root_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some()
                {
                    return;
                }
            }
            let Ok(Some(goal)) = runtime.inner.config.store.get_goal(&root_id).await else {
                return;
            };
            if goal.get("status").and_then(Value::as_str) != Some("active") {
                return;
            }
            let snap = runtime.tree_runtime_snapshot(&root_id).await;
            if snap.waiting_user || !snap.busy_sessions.is_empty() {
                return;
            }
            let _ = runtime.request_goal_check(&root_id).await;
        });
    }

    async fn resolve_session_directory(&self, session_id: &str) -> String {
        self.inner
            .config
            .store
            .get_session(session_id)
            .await
            .ok()
            .flatten()
            .and_then(|s| {
                s.pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| ".".to_owned())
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

    async fn publish_goal_updated(
        &self,
        root_id: &str,
        goal_id: &str,
        status: &str,
        reason: &str,
        goal: Value,
    ) {
        let directory = self.resolve_session_directory(root_id).await;
        let mut envelope = EventEnvelope::now(
            "goal.updated",
            json!({
                "rootID": root_id,
                "goalID": goal_id,
                "status": status,
                "reason": reason,
                "goal": goal,
            }),
        );
        envelope.location = Some(EventLocation { directory });
        self.inner.config.sink.publish(envelope);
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

fn is_continuation_prompt(text: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "devam",
        "continue",
        "resume",
        "keep going",
        "go on",
        "carry on",
        "proceed",
        "tamamla",
        "bitir",
        "tekrar",
        "düzelt",
        "duzelt",
        "kontrol",
        "fix",
        "finish",
        "try again",
        "retry",
        "eksik",
        "check",
    ];
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

trait JobKindExt {
    fn label(&self) -> &'static str;
}

impl JobKindExt for JobKind {
    fn label(&self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Prompt => "prompt",
            Self::Restart => "restart",
        }
    }
}

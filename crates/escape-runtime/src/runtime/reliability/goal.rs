use std::collections::HashSet;
use std::path::PathBuf;

use escape_jobs::{JobKind, JobScheduleSpec, NewJob};
use escape_observer::HostFlag;
use escape_store::GoalPatch;
use escape_types::{EventEnvelope, EventLocation, GoalId, now_millis};
use serde_json::{Value, json};

use crate::Runtime;

const MAX_BOOT_RECOVERY_RESUMES: usize = 3;

impl Runtime {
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
                    .set_goal(escape_store::NewGoal {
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

    #[allow(clippy::too_many_lines)]
    async fn enqueue_boot_resume_for_root(
        &self,
        jobs: &escape_jobs::JobService,
        existing_jobs: &[escape_jobs::Job],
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
        let is_planned_update =
            root_row.get("idleReason").and_then(Value::as_str) == Some("update");
        let recent_resumes = existing_jobs
            .iter()
            .filter(|j| {
                j.label.as_deref() == Some("runtime:recovery_resume")
                    && j.notify_session_id.as_deref() == Some(root_id)
                    && j.reason.as_deref().is_some_and(|r| r.contains(&goal_id))
            })
            .count();
        if !is_planned_update && recent_resumes >= MAX_BOOT_RECOVERY_RESUMES {
            if let Ok(Some(updated)) = store
                .update_goal(
                    &goal_id,
                    GoalPatch {
                        status: Some("blocked".to_owned()),
                        ..GoalPatch::default()
                    },
                )
                .await
            {
                self.publish_goal_updated(
                    root_id,
                    &goal_id,
                    "blocked",
                    "boot_recovery_cap",
                    updated,
                )
                .await;
            }
            return;
        }
        let directory = self.resolve_session_directory(root_id).await;
        if let Err(error) = jobs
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
            .await
        {
            tracing::warn!(
                root_id = %root_id,
                goal_id = %goal_id,
                %error,
                "failed to enqueue boot recovery resume job"
            );
        }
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
                    let notified = runtime.inner.roster_wake.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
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
                        () = &mut notified => {}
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

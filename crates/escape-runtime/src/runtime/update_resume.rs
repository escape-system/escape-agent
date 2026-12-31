//! Verbatim state snapshot & replay for planned self-update restarts.
//!
//! Unlike a crash (`kill -9`), a planned self-update pauses new actor wakeups
//! (while still durably appending incoming prompts to SQLite `session_inbox`),
//! drains briefly, snapshots every live session/coordinator/worker/retry/job/
//! goal/mission/automation, and replays everything cleanly on the new binary
//! with zero false `"failed"` alarms and zero crash-loop counter penalties.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use escape_jobs::{JobKind, JobScheduleSpec, JobState, NewJob};
use escape_store::{Delivery, NewInbox};
use escape_types::{MessageId, now_millis};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Runtime, RuntimeError};

/// Serializable snapshot of one active session preserved across an update restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionSnapshot {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator_id: Option<String>,
    pub root_id: String,
    pub role: String,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub directory: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_cap: Option<u32>,
    pub waiting_permission: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_policy_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_assistant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_tool_calls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_goal_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_mission_id: Option<String>,
    pub was_busy: bool,
}

/// Serializable snapshot of a running conveyor command job interrupted by update.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateJobSnapshot {
    pub id: String,
    pub lane: String,
    pub command: String,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_session_id: Option<String>,
    pub notify_on_finish: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// True only for known read-only / verification / build commands that are
    /// safe to re-queue automatically after restart.
    pub idempotent: bool,
}

/// Full runtime snapshot written before a planned self-update restart.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUpdateSnapshot {
    pub captured_at: i64,
    #[serde(default)]
    pub sessions: Vec<UpdateSessionSnapshot>,
    #[serde(default)]
    pub interrupted_jobs: Vec<UpdateJobSnapshot>,
}

/// Context passed to [`Runtime::resume_from_update_snapshot`].
#[derive(Debug, Clone, Copy)]
pub struct UpdateResumeContext<'a> {
    pub update_id: &'a str,
    pub from_version: &'a str,
    pub to_version: &'a str,
    pub downtime_ms: i64,
    pub restored_permissions: usize,
    pub rolled_back: bool,
    pub rollback_reason: Option<&'a str>,
}

/// Counts returned after replaying a [`RuntimeUpdateSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateResumeSummary {
    pub resumed_sessions: usize,
    pub requeued_jobs: usize,
    pub surfaced_jobs: usize,
}

/// Conservatively determines whether an interrupted shell command is safe to
/// re-queue automatically without duplicating destructive side effects.
#[must_use]
pub fn is_idempotent_command(command: &str, label: Option<&str>) -> bool {
    if label.is_some_and(|l| l.starts_with("verify:")) {
        return true;
    }
    let trimmed = command.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    // Reject obvious chained mutating/network verbs.
    for danger in [
        "git push",
        "git commit",
        "git tag",
        "rm -rf",
        "rm -r",
        "mv ",
        "systemctl",
        "curl -x post",
        "curl -x put",
        "curl -x delete",
        "npm publish",
        "cargo publish",
    ] {
        if trimmed.contains(danger) {
            return false;
        }
    }
    [
        "cargo check",
        "cargo test",
        "cargo clippy",
        "cargo fmt --",
        "cargo build",
        "git status",
        "git diff",
        "git log",
        "bun test",
        "npm test",
        "pnpm test",
        "pytest",
    ]
    .iter()
    .any(|prefix| trimmed.starts_with(prefix))
}

impl Runtime {
    /// Pause new actor wakeups during a planned self-update drain/snapshot.
    /// Incoming prompts still persist durably to SQLite `session_inbox`.
    pub fn pause_admission_for_update(&self) {
        self.inner.update_draining.store(true, Ordering::SeqCst);
    }

    /// Re-enable actor wakeups after an update abort or post-boot resume replay.
    pub fn resume_admission_after_update(&self) {
        self.inner.update_draining.store(false, Ordering::SeqCst);
    }

    /// Re-enable actor wakeups and wake every non-archived session holding a
    /// deliverable inbox row admitted while update draining was active.
    pub async fn resume_and_wake_after_update(&self) {
        self.resume_admission_after_update();
        self.wake_pending_sessions().await;
    }

    /// Wakes every non-archived session that has a deliverable inbox row.
    pub async fn wake_pending_sessions(&self) {
        if self.inner.shutdown.is_cancelled() || self.is_update_draining() {
            return;
        }
        let sessions = match self.list_all_sessions().await {
            Ok(sessions) => sessions,
            Err(error) => {
                tracing::warn!(%error, "could not list sessions while waking pending inbox rows");
                return;
            }
        };
        for session in sessions {
            if session
                .pointer("/time/archived")
                .is_some_and(|v| !v.is_null())
            {
                continue;
            }
            let Some(id) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            match self.next_deliverable(id).await {
                Ok(Some(_)) => {
                    if let Err(error) = self.notify_local(id).await {
                        tracing::warn!(
                            session = %id,
                            %error,
                            "failed to wake session with pending inbox row"
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        session = %id,
                        %error,
                        "failed to inspect pending inbox rows"
                    );
                }
            }
        }
    }

    /// Whether admission is currently paused for a planned self-update restart.
    #[must_use]
    pub fn is_update_draining(&self) -> bool {
        self.inner.update_draining.load(Ordering::SeqCst)
    }

    /// Whether zero active sessions, harness turns, or non-update running jobs remain.
    pub async fn is_idle_for_update(&self) -> bool {
        let has_running_actor = self
            .inner
            .actors
            .lock()
            .expect("actors")
            .values()
            .any(|handle| handle.running.load(Ordering::SeqCst));
        if has_running_actor {
            return false;
        }
        let has_harness = !self
            .inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .is_empty();
        if has_harness {
            return false;
        }
        if let Some(jobs) = self.jobs() {
            let active = jobs.jobs(None, true).await;
            if active.iter().any(|job| {
                !job.state.is_terminal()
                    && !matches!(job.state, JobState::PendingRestart)
                    && job.label.as_deref() != Some("runtime:auto_retry")
                    && job.label.as_deref() != Some("system:update")
            }) {
                return false;
            }
        }
        true
    }

    /// Wait up to `grace` for active sessions and running jobs to settle cleanly.
    pub async fn wait_for_update_drain(&self, grace: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            if self.is_idle_for_update().await {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Capture verbatim state of every active session and running job right
    /// before stopping the server for a planned self-update.
    #[allow(clippy::too_many_lines)]
    pub async fn snapshot_for_update(&self) -> RuntimeUpdateSnapshot {
        let mut sids: HashSet<String> = self
            .inner
            .actors
            .lock()
            .expect("actors")
            .keys()
            .cloned()
            .collect();
        for sid in self
            .inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .iter()
        {
            sids.insert(sid.clone());
        }
        for (sid, count) in self
            .inner
            .pending_permissions
            .lock()
            .expect("pending permissions")
            .iter()
        {
            if *count > 0 {
                sids.insert(sid.clone());
            }
        }
        let store = &self.inner.config.store;
        let mut sessions = Vec::with_capacity(sids.len());
        let mut sorted_sids: Vec<String> = sids.into_iter().collect();
        sorted_sids.sort();
        for sid in sorted_sids {
            let Ok(Some(node)) = store.session_node(&sid).await else {
                continue;
            };
            let info = store.get_session(&sid).await.ok().flatten();
            let meta = info.as_ref().and_then(|v| v.get("metadata"));
            let directory = self.resolve_session_directory(&sid).await;
            let (last_assistant_id, open_tool_calls) = self.open_step_snapshot(&sid).await;
            let active_goal_id = store
                .get_goal(&node.root_id)
                .await
                .ok()
                .flatten()
                .filter(|g| g.get("status").and_then(Value::as_str) == Some("active"))
                .and_then(|g| g.get("id").and_then(Value::as_str).map(str::to_owned));
            let active_mission_id = store
                .active_mission(&node.root_id)
                .await
                .ok()
                .flatten()
                .map(|m| m.id);
            sessions.push(UpdateSessionSnapshot {
                session_id: sid.clone(),
                parent_id: node.parent_id,
                peer_id: node.peer_id,
                coordinator_id: node.coordinator_id,
                root_id: node.root_id,
                role: node.role.clone(),
                agent: node.agent,
                model: node.model,
                directory,
                step: self.current_step(&sid),
                step_cap: self.current_step_cap(&sid),
                waiting_permission: self.is_waiting_permission(&sid),
                acp_session_id: meta
                    .and_then(|m| m.get(escape_types::ACP_SESSION_ID_METADATA_KEY))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                acp_policy_signature: meta
                    .and_then(|m| m.get(escape_types::ACP_POLICY_SIGNATURE_METADATA_KEY))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                last_assistant_id,
                open_tool_calls,
                active_goal_id,
                active_mission_id,
                was_busy: self.is_actor_running(&sid),
            });
        }

        let mut interrupted_jobs = Vec::new();
        if let Some(jobs) = self.jobs() {
            for job in jobs.jobs(None, true).await {
                if job.kind != JobKind::Command {
                    continue;
                }
                if !matches!(job.state, JobState::Running) {
                    continue;
                }
                let idempotent = is_idempotent_command(&job.command, job.label.as_deref());
                interrupted_jobs.push(UpdateJobSnapshot {
                    id: job.id,
                    lane: job.lane,
                    command: job.command,
                    cwd: job.cwd.to_string_lossy().into_owned(),
                    owner_session: job.owner_session,
                    notify_session_id: job.notify_session_id,
                    notify_on_finish: job.notify_on_finish,
                    subscribers: job.subscribers,
                    depends_on: job.depends_on,
                    label: job.label,
                    reason: job.reason,
                    idempotent,
                });
            }
        }

        RuntimeUpdateSnapshot {
            captured_at: now_millis(),
            sessions,
            interrupted_jobs,
        }
    }

    async fn open_step_snapshot(&self, session_id: &str) -> (Option<String>, Vec<String>) {
        let Ok(messages) = self.list_all_messages(session_id).await else {
            return (None, Vec::new());
        };
        let Some(last) = messages
            .iter()
            .rev()
            .find(|m| m.get("type").and_then(Value::as_str) == Some("assistant"))
        else {
            return (None, Vec::new());
        };
        let id = last.get("id").and_then(Value::as_str).map(str::to_owned);
        let open_tools = last
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|part| {
                part.get("type").and_then(Value::as_str) == Some("tool")
                    && matches!(
                        part.pointer("/state/status").and_then(Value::as_str),
                        Some("pending" | "running")
                    )
            })
            .filter_map(|part| part.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect();
        (id, open_tools)
    }

    /// Mark snapshotted active sessions as `idle_reason = "update"` right before
    /// shutdown so boot recovery treats them as planned updates (never false
    /// `"failed"` or crash-loop exhaustion).
    pub async fn mark_sessions_updating(&self, snapshot: &RuntimeUpdateSnapshot) {
        let store = &self.inner.config.store;
        let now = now_millis();
        for sess in &snapshot.sessions {
            let _ = store
                .mark_session_idle_with_reason(&sess.session_id, now, "interrupted", Some("update"))
                .await;
        }
    }

    /// Replay a captured [`RuntimeUpdateSnapshot`] after the new server passes
    /// its health gate. Safe to invoke once per `update_id` (inbox message IDs
    /// are deterministic).
    #[allow(clippy::too_many_lines)]
    pub async fn resume_from_update_snapshot(
        &self,
        ctx: &UpdateResumeContext<'_>,
        snapshot: &RuntimeUpdateSnapshot,
    ) -> Result<UpdateResumeSummary, RuntimeError> {
        let update_id = ctx.update_id;
        let from_version = ctx.from_version;
        let to_version = ctx.to_version;
        let downtime_ms = ctx.downtime_ms;
        let restored_permissions = ctx.restored_permissions;
        let rolled_back = ctx.rolled_back;
        let rollback_reason = ctx.rollback_reason;
        let mut summary = UpdateResumeSummary::default();
        let mut non_idempotent_by_session: std::collections::HashMap<
            String,
            Vec<&UpdateJobSnapshot>,
        > = std::collections::HashMap::new();

        if let Some(jobs) = self.jobs() {
            for job in &snapshot.interrupted_jobs {
                if job.idempotent {
                    let owner = job
                        .owner_session
                        .clone()
                        .or_else(|| job.subscribers.first().cloned());
                    let notify_sid = job.notify_session_id.clone().or_else(|| owner.clone());
                    let extra_subs: Vec<String> = job
                        .subscribers
                        .iter()
                        .filter(|sub| {
                            owner.as_deref() != Some(sub.as_str())
                                && notify_sid.as_deref() != Some(sub.as_str())
                        })
                        .cloned()
                        .collect();
                    let coalesce_rev = (!extra_subs.is_empty())
                        .then(|| format!("update_resume:{update_id}:{}", job.id));
                    let res = jobs
                        .enqueue_detailed(
                            job.lane.clone(),
                            NewJob {
                                kind: JobKind::Command,
                                command: job.command.clone(),
                                cwd: PathBuf::from(&job.cwd),
                                priority: 50,
                                owner_session: owner,
                                notify_session_id: notify_sid,
                                notify_on_finish: job.notify_on_finish,
                                prompt: None,
                                reason: Some(format!("Re-queued after self-update {update_id}")),
                                label: job.label.clone(),
                                tree_rev: coalesce_rev.clone(),
                                depends_on: job.depends_on.clone(),
                                hold: false,
                                schedule: if extra_subs.is_empty() {
                                    Some(JobScheduleSpec::default())
                                } else {
                                    None
                                },
                            },
                        )
                        .await;
                    match res {
                        Ok(enqueued) => {
                            if let Some(rev) = coalesce_rev {
                                for sub in extra_subs {
                                    let active = jobs.job(&enqueued.id).await.is_some_and(|j| {
                                        matches!(j.state, JobState::Queued | JobState::Running)
                                    });
                                    if !active {
                                        tracing::warn!(
                                            job = %enqueued.id,
                                            subscriber = %sub,
                                            "re-queued job settled before restoring subscriber"
                                        );
                                        continue;
                                    }
                                    match jobs
                                        .enqueue_detailed(
                                            job.lane.clone(),
                                            NewJob {
                                                kind: JobKind::Command,
                                                command: job.command.clone(),
                                                cwd: PathBuf::from(&job.cwd),
                                                priority: 50,
                                                owner_session: Some(sub.clone()),
                                                notify_session_id: Some(sub.clone()),
                                                notify_on_finish: job.notify_on_finish,
                                                prompt: None,
                                                reason: Some(format!(
                                                    "Re-subscribe after self-update {update_id}"
                                                )),
                                                label: job.label.clone(),
                                                tree_rev: Some(rev.clone()),
                                                depends_on: Vec::new(),
                                                hold: false,
                                                schedule: None,
                                            },
                                        )
                                        .await
                                    {
                                        Ok(sub_res) if !sub_res.subscribed => {
                                            let _ = jobs.cancel(&sub_res.id).await;
                                            tracing::warn!(
                                                job = %enqueued.id,
                                                cancelled_dup = %sub_res.id,
                                                subscriber = %sub,
                                                "cancelled duplicate job created while restoring subscriber"
                                            );
                                        }
                                        Ok(_) => {}
                                        Err(error) => {
                                            tracing::warn!(
                                                job = %enqueued.id,
                                                subscriber = %sub,
                                                %error,
                                                "failed to restore subscriber on re-queued job"
                                            );
                                        }
                                    }
                                }
                            }
                            summary.requeued_jobs += 1;
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(
                                update_id = %update_id,
                                job = %job.id,
                                %error,
                                "failed to re-queue idempotent job after update; surfacing to session"
                            );
                        }
                    }
                }
                summary.surfaced_jobs += 1;
                if let Some(owner) = job
                    .notify_session_id
                    .as_deref()
                    .or(job.owner_session.as_deref())
                {
                    non_idempotent_by_session
                        .entry(owner.to_owned())
                        .or_default()
                        .push(job);
                }
            }
        }

        // Release admission pause before waking resumed sessions.
        self.resume_admission_after_update();

        let store = &self.inner.config.store;
        for sess in &snapshot.sessions {
            // Skip waking a session solely blocked on an unanswered human permission prompt:
            // the prompt itself was restored onto `PermissionBroker`.
            if sess.waiting_permission {
                continue;
            }
            if store.get_session(&sess.session_id).await?.is_none() {
                continue;
            }
            let msg_id = format!("msg_upd_resume_{update_id}_{}", sess.session_id);
            if store
                .get_message(&sess.session_id, &msg_id)
                .await?
                .is_some()
            {
                continue;
            }
            let already_in_inbox = store
                .list_inbox(&sess.session_id)
                .await?
                .iter()
                .any(|item| item.get("id").and_then(Value::as_str) == Some(msg_id.as_str()));
            if already_in_inbox {
                continue;
            }
            let mut body = String::new();
            if rolled_back {
                let reason = rollback_reason.unwrap_or("health gate failed");
                let _ = writeln!(
                    body,
                    "<update-rolled-back id=\"{update_id}\" attempted=\"{to_version}\" restored=\"{from_version}\" reason=\"{reason}\" downtime_ms=\"{downtime_ms}\">"
                );
                body.push_str(
                    "Self-update failed its health gate and rolled back cleanly to the previous version. Continue immediately from where you left off without redoing completed work.\n",
                );
            } else {
                let _ = writeln!(
                    body,
                    "<update-resume id=\"{update_id}\" from=\"{from_version}\" to=\"{to_version}\" downtime_ms=\"{downtime_ms}\">"
                );
                body.push_str(
                    "Server updated cleanly and resumed exact prior state. Continue immediately from where you left off without redoing completed work.\n",
                );
            }
            if let Some(step) = sess.step {
                let _ = writeln!(body, "Previous step: {step}");
            }
            if !sess.open_tool_calls.is_empty() {
                let _ = writeln!(
                    body,
                    "In-flight tool calls at restart: {}",
                    sess.open_tool_calls.join(", ")
                );
            }
            if restored_permissions > 0 {
                let _ = writeln!(
                    body,
                    "Restored pending permission prompts awaiting human reply: {restored_permissions}"
                );
            }
            if let Some(jobs) = non_idempotent_by_session.remove(&sess.session_id) {
                body.push_str(
                    "Non-idempotent running shell jobs interrupted by update (NOT auto-re-run; inspect state before retrying):\n",
                );
                for job in jobs {
                    let _ = writeln!(
                        body,
                        "- `{}` in `{}` (id `{}`)",
                        job.command, job.cwd, job.id
                    );
                }
            }
            body.push_str(if rolled_back {
                "</update-rolled-back>"
            } else {
                "</update-resume>"
            });

            let item = NewInbox {
                id: MessageId::from_wire(msg_id).into_inner(),
                session_id: sess.session_id.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": body,
                    "metadata": {
                        "source": "update_resume",
                        "updateID": update_id,
                        "fromVersion": from_version,
                        "toVersion": to_version,
                        "rolledBack": rolled_back,
                    }
                }),
                delivery: Delivery::Steer,
            };
            match self.enqueue_and_emit(item).await {
                Ok(_) => {
                    summary.resumed_sessions += 1;
                    if let Err(error) = self.notify(&sess.session_id).await {
                        tracing::warn!(
                            session = %sess.session_id,
                            update_id = %update_id,
                            %error,
                            "failed to wake session after enqueueing update resume"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        session = %sess.session_id,
                        update_id = %update_id,
                        %error,
                        "failed to enqueue update resume prompt"
                    );
                }
            }
        }
        self.wake_pending_sessions().await;
        Ok(summary)
    }
}

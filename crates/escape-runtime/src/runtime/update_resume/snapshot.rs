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
}

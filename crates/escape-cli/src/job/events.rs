//! Job conveyor event bridge: lifecycle events onto SSE and completion notifications.

use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use escape_jobs::{BoxFuture, Job, JobKind, JobState};
use escape_store::Store;
use escape_types::{EventEnvelope, EventLocation};
use serde_json::{Value, json};

use super::delivery::{
    deliver_completion_notifications, deliver_session_message_with_kind, finish_targets,
};

/// Bridges job conveyor lifecycle transitions onto SSE events, SQLite,
/// and automatic LLM completion/timer wakeups.
#[derive(Clone)]
pub(crate) struct BusJobEvents {
    bus: tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    directory: String,
    store: Option<Arc<Store>>,
    persist_tx: Option<tokio::sync::mpsc::UnboundedSender<Value>>,
    runtime_slot: Arc<StdMutex<Option<Arc<escape_runtime::Runtime>>>>,
}

impl BusJobEvents {
    pub(crate) fn new(
        bus: tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
        directory: String,
        store: Option<Arc<Store>>,
    ) -> Self {
        let persist_tx = store.as_ref().map(|s| {
            let store = Arc::clone(s);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
            tokio::spawn(async move {
                while let Some(value) = rx.recv().await {
                    if let Err(error) = store.save_job(&value).await {
                        tracing::warn!(%error, "job persistence failed");
                    }
                }
            });
            tx
        });
        Self {
            bus,
            directory,
            store,
            persist_tx,
            runtime_slot: Arc::new(StdMutex::new(None)),
        }
    }

    pub(crate) fn set_runtime(&self, runtime: &Arc<escape_runtime::Runtime>) {
        *self
            .runtime_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(runtime));
    }

    fn runtime(&self) -> Option<Arc<escape_runtime::Runtime>> {
        self.runtime_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn publish_event(&self, kind: &str, data: Value) {
        let mut event = EventEnvelope::now(kind, data);
        event.location = Some(EventLocation {
            directory: self.directory.clone(),
        });
        let _ = self.bus.send(Arc::new(event));
    }
}

impl escape_jobs::JobEvents for BusJobEvents {
    fn changed(&self, job: &Job) {
        if let Some(tx) = &self.persist_tx
            && let Ok(value) = serde_json::to_value(job)
        {
            let _ = tx.send(value);
        }
        let mut data = json!({
            "lane": &job.lane,
            "job": job,
            "ticket": job,
        });
        if let Some(session) = &job
            .notify_session_id
            .as_ref()
            .or(job.owner_session.as_ref())
        {
            data["sessionID"] = Value::String((*session).clone());
        }
        self.publish_event(job_event_kind(&job.state), data.clone());
        if job.kind == JobKind::Command
            && let Some(compat_kind) = compat_lane_event_kind(&job.state)
        {
            self.publish_event(compat_kind, data);
        }

        if job.notify_on_finish
            && !matches!(job.kind, JobKind::Restart | JobKind::Prompt)
            && matches!(
                job.state,
                JobState::Succeeded { .. } | JobState::Failed { .. } | JobState::Cancelled
            )
            && let Some(store) = self.store.clone()
        {
            let targets = finish_targets(job);
            if !targets.is_empty() {
                let job_copy = job.clone();
                let bus = self.bus.clone();
                let dir = self.directory.clone();
                let runtime = self.runtime();
                tokio::spawn(async move {
                    deliver_completion_notifications(
                        &store,
                        &bus,
                        &dir,
                        runtime.as_ref(),
                        &job_copy,
                        &targets,
                    )
                    .await;
                });
            }
        }
    }

    fn persist_sync<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(store) = &self.store else {
                return Ok(());
            };
            let val = serde_json::to_value(job).map_err(|e| e.to_string())?;
            store.save_job(&val).await.map_err(|e| e.to_string())
        })
    }

    fn prompt_due(&self, job: &Job, run_number: u32, due_ms: i64) {
        let Some(sid) = job
            .notify_session_id
            .clone()
            .or_else(|| job.owner_session.clone())
        else {
            return;
        };
        let Some(prompt) = job.prompt.clone().filter(|p| !p.trim().is_empty()) else {
            return;
        };
        let Some(store) = self.store.clone() else {
            return;
        };
        let job_id = job.id.clone();
        let label = job.label.clone();
        let bus = self.bus.clone();
        let dir = self.directory.clone();
        let runtime = self.runtime();
        tokio::spawn(async move {
            let msg_id = format!("msg_{job_id}_{run_number}");
            let is_runtime_wakeup = label.as_deref().is_some_and(|l| l.starts_with("runtime:"));
            let (kind, text, metadata) = if is_runtime_wakeup {
                let source = label.as_deref().unwrap_or("runtime:wakeup");
                (
                    "synthetic",
                    prompt,
                    Some(json!({ "source": source, "jobID": job_id, "runNumber": run_number })),
                )
            } else {
                (
                    "user",
                    format!("[Scheduled Job `{job_id}` (run #{run_number})]\n{prompt}"),
                    None,
                )
            };
            deliver_session_message_with_kind(
                &store,
                &bus,
                &dir,
                runtime.as_ref(),
                &sid,
                &msg_id,
                kind,
                &text,
                metadata,
                due_ms,
            )
            .await;
        });
    }
}

fn job_event_kind(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "job.queued",
        JobState::Scheduled { .. } | JobState::WaitingDep { .. } => "job.scheduled",
        JobState::Held => "job.held",
        JobState::Running => "job.started",
        JobState::PendingRestart => "job.restarting",
        JobState::Merged { .. } => "job.merged",
        JobState::Succeeded { .. } | JobState::Failed { .. } => "job.finished",
        JobState::Cancelled => "job.cancelled",
    }
}

fn compat_lane_event_kind(state: &JobState) -> Option<&'static str> {
    match state {
        JobState::Queued => Some("lane.queued"),
        JobState::Running => Some("lane.started"),
        JobState::Succeeded { .. } | JobState::Failed { .. } => Some("lane.finished"),
        JobState::Cancelled | JobState::Merged { .. } => Some("lane.cancelled"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use escape_jobs::{Job, JobEvents, JobKind, JobState};
    use escape_store::{NewSession, Store};

    use super::BusJobEvents;

    fn job(id: &str, kind: JobKind) -> Job {
        Job {
            id: id.to_owned(),
            kind,
            lane: "deploy".to_owned(),
            command: "deploy api".to_owned(),
            cwd: std::path::PathBuf::from("/repo"),
            priority: 0,
            owner_session: Some("ses_cli_deploy".to_owned()),
            notify_session_id: Some("ses_cli_deploy".to_owned()),
            notify_on_finish: true,
            prompt: None,
            reason: None,
            label: Some("deploy api".to_owned()),
            state: JobState::Succeeded { exit: 0 },
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 0,
            queued_ms: 1,
            started_ms: Some(1),
            finished_ms: Some(2),
            output_path: None,
            tree_rev: None,
            subscribers: Vec::new(),
            metadata: None,
        }
    }

    #[tokio::test]
    async fn deploy_terminal_delivers_inbox_and_skips_compat_lane_events() {
        let root = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        store
            .create_session(NewSession {
                id: "ses_cli_deploy".to_owned(),
                parent_id: None,
                project_id: "prj_cli".to_owned(),
                directory: root.path().to_string_lossy().into_owned(),
                title: Some("cli deploy".to_owned()),
                agent: Some("engineer".to_owned()),
                model: None,
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session");
        let (bus, mut rx) = tokio::sync::broadcast::channel(64);
        let events = BusJobEvents::new(
            bus,
            root.path().to_string_lossy().into_owned(),
            Some(Arc::clone(&store)),
        );
        events.changed(&job("job_cli_deploy", JobKind::Deploy));
        let mut kinds = Vec::new();
        while let Ok(event) = rx.try_recv() {
            kinds.push(event.kind.clone());
        }
        assert!(kinds.iter().any(|kind| kind == "job.finished"), "{kinds:?}");
        assert!(
            !kinds.iter().any(|kind| kind.starts_with("lane.")),
            "deploy must not emit compat lane events: {kinds:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let inbox = store.list_inbox("ses_cli_deploy").await.expect("inbox");
            if let Some(item) = inbox.first() {
                let text = item["payload"]["text"].as_str().unwrap_or_default();
                assert!(text.contains("<job-completed"), "{text}");
                assert!(text.contains("job_cli_deploy"), "{text}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "deploy notification never arrived"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut command = job("job_cli_cmd", JobKind::Command);
        command.notify_on_finish = false;
        events.changed(&command);
        let mut command_kinds = Vec::new();
        while let Ok(event) = rx.try_recv() {
            command_kinds.push(event.kind.clone());
        }
        assert!(
            command_kinds.iter().any(|kind| kind == "lane.finished"),
            "command compat event missing: {command_kinds:?}"
        );
        assert!(!command_kinds.iter().any(|kind| kind == "lane.held"));
    }
}

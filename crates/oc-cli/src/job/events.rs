//! Job conveyor event bridge: lifecycle events onto SSE and completion notifications.

use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use oc_jobs::{BoxFuture, Job, JobKind, JobState};
use oc_store::Store;
use oc_types::{EventEnvelope, EventLocation};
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
    runtime_slot: Arc<StdMutex<Option<Arc<oc_runtime::Runtime>>>>,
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

    pub(crate) fn set_runtime(&self, runtime: &Arc<oc_runtime::Runtime>) {
        *self
            .runtime_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(runtime));
    }

    fn runtime(&self) -> Option<Arc<oc_runtime::Runtime>> {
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

impl oc_jobs::JobEvents for BusJobEvents {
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

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use escape_jobs::{BoxFuture, Job, JobKind, JobState};
use escape_store::{Delivery, Store};
use escape_types::{EventEnvelope, EventLocation};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::delivery::{
    deliver_completion_notifications, deliver_session_message_with_kind, finish_targets,
};

const MAX_TERMINAL_DEDUP: usize = 1024;

struct PersistOp {
    value: Value,
    ack: Option<oneshot::Sender<Result<(), String>>>,
}

#[derive(Default)]
struct TerminalDedup {
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl TerminalDedup {
    fn record(&mut self, key: String) -> bool {
        if !self.seen.insert(key.clone()) {
            return false;
        }
        self.order.push_back(key);
        while self.order.len() > MAX_TERMINAL_DEDUP {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        true
    }
}

/// Bridges job conveyor lifecycle transitions onto SSE events, SQLite,
/// and automatic LLM completion/timer wakeups.
#[derive(Clone)]
pub(crate) struct BusJobEvents {
    bus: tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    directory: String,
    store: Option<Arc<Store>>,
    persist_tx: Option<tokio::sync::mpsc::UnboundedSender<PersistOp>>,
    runtime_slot: Arc<StdMutex<Option<Arc<escape_runtime::Runtime>>>>,
    emitted_terminals: Arc<StdMutex<TerminalDedup>>,
}

impl BusJobEvents {
    pub(crate) fn new(
        bus: tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
        directory: String,
        store: Option<Arc<Store>>,
    ) -> Self {
        let persist_tx = store.as_ref().map(|s| {
            let store = Arc::clone(s);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PersistOp>();
            tokio::spawn(async move {
                while let Some(op) = rx.recv().await {
                    let result = store.save_job(&op.value).await.map_err(|e| e.to_string());
                    if let Err(ref error) = result {
                        tracing::warn!(%error, "job persistence failed");
                    }
                    if let Some(ack) = op.ack {
                        let _ = ack.send(result);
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
            emitted_terminals: Arc::new(StdMutex::new(TerminalDedup::default())),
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

    fn enqueue_persist(
        &self,
        job: &Job,
        ack: Option<oneshot::Sender<Result<(), String>>>,
    ) -> Result<(), String> {
        let Some(tx) = &self.persist_tx else {
            if let Some(ack) = ack {
                let _ = ack.send(Ok(()));
            }
            return Ok(());
        };
        let value = serde_json::to_value(job).map_err(|e| e.to_string())?;
        tx.send(PersistOp { value, ack })
            .map_err(|_| "job persistence worker stopped".to_owned())
    }

    fn publish_event(&self, kind: &str, data: Value) {
        // `changed()` is synchronous, so job lifecycle events carry the host
        // directory; durable `session.inbox.enqueued` events resolve each
        // target session's own directory in `delivery.rs`.
        let mut event = EventEnvelope::now(kind, data);
        event.location = Some(EventLocation {
            directory: self.directory.clone(),
        });
        let _ = self.bus.send(Arc::new(event));
    }
}

impl escape_jobs::JobEvents for BusJobEvents {
    fn changed(&self, job: &Job) {
        if let Err(error) = self.enqueue_persist(job, None) {
            tracing::warn!(job = %job.id, %error, "enqueue job persistence failed");
        }
        let is_terminal = matches!(
            job.state,
            JobState::Succeeded { .. } | JobState::Failed { .. } | JobState::Cancelled
        );
        if is_terminal {
            let key = format!("{}:{}", job.id, job.state.label());
            let first = self
                .emitted_terminals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .record(key);
            if !first {
                return;
            }
        }
        let mut data = json!({
            "lane": &job.lane,
            "job": job,
            "ticket": job,
        });
        if let Some(session) = job
            .notify_session_id
            .as_ref()
            .or(job.owner_session.as_ref())
        {
            data["sessionID"] = Value::String(session.clone());
        }
        self.publish_event(job_event_kind(&job.state), data.clone());
        if job.kind == JobKind::Command
            && let Some(compat_kind) = compat_lane_event_kind(&job.state)
        {
            self.publish_event(compat_kind, data);
        }

        if job.notify_on_finish
            && !matches!(job.kind, JobKind::Restart | JobKind::Prompt)
            && is_terminal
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

    fn updated_silent(&self, job: &Job) {
        if let Err(error) = self.enqueue_persist(job, None) {
            tracing::warn!(job = %job.id, %error, "enqueue silent job persistence failed");
        }
    }

    fn persist_sync<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.persist_tx.is_none() {
                return Ok(());
            }
            let (ack_tx, ack_rx) = oneshot::channel();
            self.enqueue_persist(job, Some(ack_tx))?;
            ack_rx
                .await
                .map_err(|_| "job persistence worker dropped ack".to_owned())?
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
            let (source, text) =
                if let Some(src) = label.as_deref().filter(|l| l.starts_with("runtime:")) {
                    (src.to_owned(), prompt)
                } else {
                    (
                        "scheduled_job".to_owned(),
                        format!("[Scheduled Job `{job_id}` (run #{run_number})]\n{prompt}"),
                    )
                };
            let metadata = json!({
                "source": source,
                "jobID": job_id,
                "runNumber": run_number,
            });
            deliver_session_message_with_kind(
                &store,
                &bus,
                &dir,
                runtime.as_ref(),
                &sid,
                &msg_id,
                "synthetic",
                &text,
                Some(metadata),
                Delivery::Steer,
                None,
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

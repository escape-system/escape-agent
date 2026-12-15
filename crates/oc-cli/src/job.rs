//! Job conveyor configuration, SSE/SQLite bridge, completion notifications,
//! and self-restart coordinator.

use std::collections::HashSet;
use std::sync::{
    Arc, Mutex as StdMutex, PoisonError,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use oc_jobs::{
    BoxFuture, Job, JobKind, JobRecord, JobService, JobState, RestartWakeup, RestoreError,
};
use oc_runtime::job::output::read_compact_tail;
use oc_store::{Delivery, NewEvent, NewInbox, Store, StoreError};
use oc_types::{
    Durable, EventEnvelope, EventId, EventLocation, EventPayload, InboxItem, MessageId, SessionId,
    SessionInboxEnqueued, now_millis,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// Resolves lane concurrency limits from `jobs` config (falling back to `lanes`).
pub(crate) fn job_config(config: &oc_config::ConfigService) -> oc_jobs::JobConfig {
    let val = config
        .merged()
        .get("jobs")
        .or_else(|| config.merged().get("lanes"));
    job_config_from_value(val)
}

fn job_config_from_value(value: Option<&Value>) -> oc_jobs::JobConfig {
    let Some(value) = value.and_then(Value::as_object) else {
        return oc_jobs::JobConfig::default();
    };
    if value.get("lanes").is_some_and(Value::is_object) {
        return serde_json::from_value(Value::Object(value.clone())).unwrap_or_else(|error| {
            tracing::warn!(%error, "invalid `jobs`/`lanes` configuration; using defaults");
            oc_jobs::JobConfig::default()
        });
    }
    let mut cfg = oc_jobs::JobConfig::default();
    for (lane, value) in value {
        let Some(concurrency) = value.as_u64().and_then(|n| usize::try_from(n).ok()) else {
            tracing::warn!(%lane, "ignoring non-numeric lane concurrency");
            continue;
        };
        match lane.as_str() {
            "default" => cfg.default_concurrency = concurrency,
            "max_queue" => cfg.max_queue = concurrency,
            _ => {
                cfg.lanes.insert(lane.clone(), concurrency);
            }
        }
    }
    cfg
}

/// Boot-time [`oc_jobs::JobSource`] reading `job` + legacy `lane_ticket` rows.
#[derive(Debug, Clone)]
pub(crate) struct StoreJobSource {
    store: Arc<Store>,
}

impl StoreJobSource {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self { store }
    }
}

impl oc_jobs::JobSource for StoreJobSource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        Box::pin(async move {
            let rows = self
                .store
                .jobs_all()
                .await
                .map_err(|error| RestoreError::Source(error.to_string()))?;
            rows.iter()
                .map(|row| {
                    serde_json::from_value(row.clone())
                        .map_err(|error| RestoreError::Source(error.to_string()))
                })
                .collect()
        })
    }
}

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

fn finish_targets(job: &Job) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for sid in job
        .notify_session_id
        .iter()
        .chain(job.owner_session.iter())
        .chain(job.subscribers.iter())
    {
        if !sid.is_empty() && seen.insert(sid.clone()) {
            out.push(sid.clone());
        }
    }
    out
}

async fn deliver_completion_notifications(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    runtime: Option<&Arc<oc_runtime::Runtime>>,
    job: &Job,
    targets: &[String],
) {
    let status = job.state.label();
    let duration_ms = match (job.started_ms, job.finished_ms) {
        (Some(s), Some(f)) => f.saturating_sub(s),
        _ => 0,
    };
    let tail = job
        .output_path
        .as_deref()
        .and_then(|p| read_compact_tail(p, 35, 3_500))
        .unwrap_or_default();
    let detail = match &job.state {
        JobState::Failed { exit, message } => {
            format!("exit={exit} reason=\"{message}\"")
        }
        JobState::Succeeded { exit } => format!("exit={exit}"),
        _ => String::new(),
    };
    let path_attr = job
        .output_path
        .as_ref()
        .map(|p| format!(" output_path=\"{}\"", p.display()))
        .unwrap_or_default();
    let mut body = format!(
        "<job-completed id=\"{}\" lane=\"{}\" status=\"{}\" duration_ms=\"{}\" {}{}>\ncommand: {}",
        job.id, job.lane, status, duration_ms, detail, path_attr, job.command
    );
    if !tail.is_empty() {
        body.push_str("\n\n");
        body.push_str(&tail);
    }
    body.push_str("\n</job-completed>");
    let now = now_millis();

    for sid in targets {
        let msg_id = format!("msg_job_{}_{sid}", job.id);
        deliver_session_message(store, bus, dir, runtime, sid, &msg_id, &body, now).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn deliver_session_message(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    runtime: Option<&Arc<oc_runtime::Runtime>>,
    session_id: &str,
    message_id: &str,
    text: &str,
    created_ms: i64,
) {
    deliver_session_message_with_kind(
        store, bus, dir, runtime, session_id, message_id, "user", text, None, created_ms,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn deliver_session_message_with_kind(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    runtime: Option<&Arc<oc_runtime::Runtime>>,
    session_id: &str,
    message_id: &str,
    kind: &str,
    text: &str,
    metadata: Option<Value>,
    created_ms: i64,
) {
    let Ok(Some(session)) = store.get_session(session_id).await else {
        return;
    };
    if session
        .pointer("/time/archived")
        .is_some_and(|v| !v.is_null())
    {
        return;
    }
    let mut payload = serde_json::Map::new();
    payload.insert("text".to_owned(), Value::String(text.to_owned()));
    payload.insert("time".to_owned(), json!({ "created": created_ms }));
    if let Some(meta) = metadata {
        payload.insert("metadata".to_owned(), meta);
    }
    let payload = Value::Object(payload);
    match store
        .enqueue(NewInbox {
            id: message_id.to_owned(),
            session_id: session_id.to_owned(),
            kind: kind.to_owned(),
            payload,
            delivery: Delivery::Queue,
        })
        .await
    {
        Ok(item_val) => {
            if let Ok(item) = serde_json::from_value::<InboxItem>(item_val) {
                publish_inbox_enqueued(store, bus, dir, session_id, message_id, &item).await;
            }
            if let Some(rt) = runtime
                && let Err(error) = rt.notify(session_id).await
            {
                tracing::warn!(session = %session_id, %error, "wake session after job event failed");
            }
        }
        Err(StoreError::Conflict(_)) => {}
        Err(error) => {
            tracing::warn!(session = %session_id, %error, "enqueue job notification failed");
        }
    }
}

async fn publish_inbox_enqueued(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    session_id: &str,
    inbox_id: &str,
    item: &InboxItem,
) {
    let payload = SessionInboxEnqueued {
        session_id: SessionId::from_wire(session_id),
        inbox_id: MessageId::from_wire(inbox_id),
        item: item.clone(),
    };
    let created = now_millis();
    let id = EventId::new();
    let data = payload.data();
    let Ok(seq) = store
        .append_event(NewEvent {
            id: id.as_str().to_owned(),
            aggregate_id: session_id.to_owned(),
            kind: SessionInboxEnqueued::TYPE.to_owned(),
            data: data.clone(),
            durable: true,
            version: SessionInboxEnqueued::VERSION,
            created,
        })
        .await
    else {
        return;
    };
    let envelope = EventEnvelope {
        id,
        created: Some(created),
        kind: SessionInboxEnqueued::TYPE.to_owned(),
        metadata: None,
        location: Some(EventLocation {
            directory: dir.to_owned(),
        }),
        data,
        durable: Some(Durable {
            aggregate_id: session_id.to_owned(),
            seq,
            version: SessionInboxEnqueued::VERSION,
        }),
    };
    let _ = bus.send(Arc::new(envelope));
}

/// Host restart hook triggered by `JobService` once `PendingRestart` is persisted.
#[derive(Debug, Clone)]
pub(crate) struct RestartCoordinator {
    shutdown: CancellationToken,
    restart_requested: Arc<AtomicBool>,
}

impl RestartCoordinator {
    pub(crate) fn new(shutdown: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            shutdown,
            restart_requested: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(crate) fn was_requested(&self) -> bool {
        self.restart_requested.load(Ordering::Acquire)
    }
}

impl oc_jobs::RestartHook for RestartCoordinator {
    fn request_restart<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.restart_requested.store(true, Ordering::Release);
        let shutdown = self.shutdown.clone();
        let job_id = job.id.clone();
        tracing::info!(job = %job_id, "self-restart requested; draining HTTP listeners");
        tokio::spawn(async move {
            // Yield long enough for the tool/HTTP JSON response to flush cleanly.
            tokio::time::sleep(Duration::from_millis(180)).await;
            shutdown.cancel();
        });
        Box::pin(async { Ok(()) })
    }
}

/// Delivers wakeup prompts into requester sessions after a `PendingRestart` boot.
pub(crate) async fn deliver_restart_wakeups(state: &oc_server::AppState, jobs: &JobService) {
    let wakeups = jobs.take_restart_wakeups().await;
    if wakeups.is_empty() {
        return;
    }
    let Some(store) = state.store().cloned() else {
        return;
    };
    let runtime = state.runtime().cloned();
    let dir = state.directory().to_string_lossy().into_owned();
    for wakeup in wakeups {
        publish_restart_resumed(state, &dir, &wakeup);
        if let Some(sid) = wakeup.notify_session_id.as_deref() {
            let reason_attr = wakeup
                .reason
                .as_deref()
                .map(|r| format!(" reason=\"{r}\""))
                .unwrap_or_default();
            let prompt = wakeup
                .resume_prompt
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or("Self-restart completed cleanly. Resume where you left off.");
            let text = format!(
                "<job-restart-complete id=\"{}\" downtime_ms=\"{}\"{}>\n{prompt}\n</job-restart-complete>",
                wakeup.job_id, wakeup.downtime_ms, reason_attr
            );
            let msg_id = format!("msg_restart_{}", wakeup.job_id);
            deliver_session_message(
                &store,
                state.bus(),
                &dir,
                runtime.as_ref(),
                sid,
                &msg_id,
                &text,
                wakeup.boot_ms,
            )
            .await;
        }
    }
}

fn publish_restart_resumed(state: &oc_server::AppState, dir: &str, wakeup: &RestartWakeup) {
    let mut env = EventEnvelope::now(
        "job.restart_resumed",
        serde_json::to_value(wakeup).unwrap_or(Value::Null),
    );
    env.location = Some(EventLocation {
        directory: dir.to_owned(),
    });
    let _ = state.bus().send(Arc::new(env));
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
    use oc_jobs::JobConfig;
    use serde_json::json;

    use super::job_config_from_value;

    #[test]
    fn job_config_defaults_and_flat_or_typed_shapes() {
        assert_eq!(job_config_from_value(None), JobConfig::default());
        let flat = job_config_from_value(Some(&json!({
            "cargo": 2,
            "gpu": 1,
            "default": 3,
            "max_queue": 9,
        })));
        assert_eq!(flat.concurrency_for("cargo:workspace"), 2);
        assert_eq!(flat.concurrency_for("node:workspace"), 1);
        assert_eq!(flat.default_concurrency, 3);
        assert_eq!(flat.max_queue, 9);

        let typed = job_config_from_value(Some(&json!({
            "lanes": { "gpu": 2 },
            "default_concurrency": 5,
            "max_queue": 7,
        })));
        assert_eq!(typed.lanes.get("gpu"), Some(&2));
        assert_eq!(typed.default_concurrency, 5);
        assert_eq!(typed.max_queue, 7);
    }
}

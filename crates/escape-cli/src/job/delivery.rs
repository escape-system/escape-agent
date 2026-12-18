//! Durable inbox delivery, SSE publication, and job completion notifications.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use escape_jobs::{Job, JobState};
use escape_runtime::job::output::read_compact_tail;
use escape_store::{Delivery, NewEvent, NewInbox, Store, StoreError};
use escape_types::{
    Durable, EventEnvelope, EventId, EventLocation, EventPayload, InboxItem, MessageId, SessionId,
    SessionInboxEnqueued, WaitKind, WaitStatus, now_millis,
};
use serde_json::{Value, json};

pub(super) fn finish_targets(job: &Job) -> Vec<String> {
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

pub(super) async fn deliver_completion_notifications(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    runtime: Option<&Arc<escape_runtime::Runtime>>,
    job: &Job,
    targets: &[String],
) {
    if completion_suppressed(runtime, job).await {
        return;
    }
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

/// Whether the terminal completion notification for `job` was intentionally
/// suppressed by a foreground waiter.
///
/// The foreground shell tool calls `JobService::suppress_notification` only
/// after `jobs.wait` returns the terminal job, while the job service reports
/// the terminal transition synchronously to this bridge. Checking the live job
/// and waiting briefly for the already-woken foreground waiter to flip the
/// flag closes that race: normal foreground completions produce no
/// `<job-completed>` notice, while detached/background completions keep
/// `notify_on_finish` true and deliver normally.
async fn completion_suppressed(runtime: Option<&Arc<escape_runtime::Runtime>>, job: &Job) -> bool {
    let Some(runtime) = runtime else {
        return false;
    };
    let Some(jobs) = runtime.jobs() else {
        return false;
    };
    if let Some(live) = jobs.job(&job.id).await
        && !live.notify_on_finish
    {
        return true;
    }
    let mut foreground_wait = false;
    let mut detached_wait = false;
    for session in finish_targets(job) {
        for wait in runtime.waits_snapshot(&session) {
            if wait.kind == WaitKind::Shell && wait.target_id == job.id {
                match wait.status {
                    WaitStatus::Foreground => foreground_wait = true,
                    WaitStatus::Detached => detached_wait = true,
                    _ => {}
                }
            }
        }
    }
    if detached_wait && !foreground_wait {
        return false;
    }
    // The foreground shell tool suppresses the notification right after its
    // terminal wait settles. The waiter was woken by the same transition that
    // reported this terminal state, so give it a bounded chance to flip the
    // live job flag before deciding (detached/background jobs keep the flag
    // true and deliver after the grace period).
    let grace = if foreground_wait {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(250)
    };
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        if let Some(live) = jobs.job(&job.id).await {
            if !live.notify_on_finish {
                return true;
            }
        } else {
            return false;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn deliver_session_message(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    runtime: Option<&Arc<escape_runtime::Runtime>>,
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
pub(super) async fn deliver_session_message_with_kind(
    store: &Store,
    bus: &tokio::sync::broadcast::Sender<Arc<EventEnvelope>>,
    dir: &str,
    runtime: Option<&Arc<escape_runtime::Runtime>>,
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
    let envelope = EventEnvelope::from_parts(
        id,
        Some(created),
        SessionInboxEnqueued::TYPE.to_owned(),
        None,
        Some(EventLocation {
            directory: dir.to_owned(),
        }),
        data,
        Some(Durable {
            aggregate_id: session_id.to_owned(),
            seq,
            version: SessionInboxEnqueued::VERSION,
        }),
    );
    let _ = bus.send(Arc::new(envelope));
}

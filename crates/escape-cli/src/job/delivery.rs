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
    let status = job.state.label();
    let mut body: Option<String> = None;
    let now = now_millis();

    for sid in targets {
        if completion_suppressed_for_target(runtime, job, targets, sid).await {
            continue;
        }
        let text = body.get_or_insert_with(|| format_completion_body(job, status));
        let msg_id = format!("msg_job_{}_{sid}", job.id);
        let metadata = json!({
            "source": "job",
            "jobID": job.id,
            "lane": job.lane,
            "status": status,
        });
        deliver_session_message_with_kind(
            store,
            bus,
            dir,
            runtime,
            sid,
            &msg_id,
            "synthetic",
            text,
            Some(metadata),
            Delivery::Steer,
            Some(&job.id),
            now,
        )
        .await;
    }
}

fn format_completion_body(job: &Job, status: &str) -> String {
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
    body
}

/// Whether the terminal completion notification for `job` and `target_sid` was
/// intentionally suppressed by a foreground waiter.
///
/// The foreground shell tool calls `JobService::suppress_notification` only
/// after `jobs.wait` returns the terminal job, while the job service reports
/// the terminal transition synchronously to this bridge. Waiting while any
/// foreground shell wait remains active (plus a 2s grace period once the wait
/// disappears) closes that race under heavy contention without causing
/// duplicate `<job-completed>` notices, while detached completions deliver
/// immediately.
async fn completion_suppressed_for_target(
    runtime: Option<&Arc<escape_runtime::Runtime>>,
    job: &Job,
    targets: &[String],
    target_sid: &str,
) -> bool {
    let Some(runtime) = runtime else {
        return false;
    };
    let Some(jobs) = runtime.jobs() else {
        return false;
    };
    let mut grace_deadline: Option<tokio::time::Instant> = None;
    loop {
        if jobs.is_job_suppressed_for(&job.id, target_sid).await {
            return true;
        }
        let live = jobs.job(&job.id).await;
        if live.as_ref().is_some_and(|j| !j.notify_on_finish) {
            return true;
        }

        let mut any_foreground = false;
        let mut target_detached = false;
        for session in targets {
            for wait in runtime.waits_snapshot(session) {
                if wait.kind == WaitKind::Shell && wait.target_id == job.id {
                    match wait.status {
                        WaitStatus::Foreground => any_foreground = true,
                        WaitStatus::Detached if session == target_sid => {
                            target_detached = true;
                        }
                        _ => {}
                    }
                }
            }
        }

        if any_foreground {
            // Keep waiting while a foreground waiter is still active (even if
            // the job was already pruned from memory) so contention never
            // emits a duplicate `<job-completed>` notice.
            grace_deadline = None;
            tokio::time::sleep(Duration::from_millis(15)).await;
            continue;
        }
        if target_detached {
            return false;
        }
        if live.is_none() {
            // No foreground wait remains and the job is no longer in memory;
            // exit promptly rather than lingering during shutdown or pruning.
            return false;
        }
        let deadline = *grace_deadline
            .get_or_insert_with(|| tokio::time::Instant::now() + Duration::from_secs(2));
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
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
    delivery: Delivery,
    suppress_guard_job_id: Option<&str>,
    created_ms: i64,
) {
    let session = match store.get_session(session_id).await {
        Ok(Some(session)) => session,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(session = %session_id, message_id = %message_id, %error, "load session for job notification failed");
            return;
        }
    };
    if session
        .pointer("/time/archived")
        .is_some_and(|v| !v.is_null())
    {
        return;
    }
    let session_dir = session
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(dir);
    if let (Some(rt), Some(job_id)) = (runtime, suppress_guard_job_id)
        && let Some(jobs) = rt.jobs()
        && (jobs.is_job_suppressed_for(job_id, session_id).await
            || jobs
                .job(job_id)
                .await
                .is_some_and(|live| !live.notify_on_finish))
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
            delivery,
        })
        .await
    {
        Ok(item_val) => {
            match serde_json::from_value::<InboxItem>(item_val) {
                Ok(item) => {
                    publish_inbox_enqueued(store, bus, session_dir, session_id, message_id, &item)
                        .await;
                }
                Err(error) => {
                    tracing::warn!(
                        session = %session_id,
                        message_id = %message_id,
                        %error,
                        "decode enqueued job inbox item failed"
                    );
                }
            }
            if let Some(rt) = runtime
                && let Err(error) = rt.notify(session_id).await
            {
                tracing::warn!(session = %session_id, %error, "wake session after job event failed");
            }
        }
        Err(StoreError::Conflict(error)) => {
            tracing::debug!(
                session = %session_id,
                message_id = %message_id,
                %error,
                "job notification already enqueued"
            );
        }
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
    let seq = match store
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
    {
        Ok(seq) => seq,
        Err(error) => {
            tracing::warn!(
                session = %session_id,
                inbox_id = %inbox_id,
                %error,
                "append session.inbox.enqueued event failed"
            );
            return;
        }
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

//! Waiting for standalone manual compactions to settle.

use std::sync::Arc;

use anyhow::{Context, bail};
use escape_store::Store;
use escape_types::EventEnvelope;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio::time::{Duration, Instant, sleep_until};

use crate::run::TerminalHost;

use super::fault::RESYNC_BUDGET;

/// Wait until a manual compaction request (`inbox_id`) settles with
/// `session.compaction.ended` or `session.compaction.failed`.
///
/// Standalone compactions emit compaction lifecycle events and idle status
/// transitions rather than `session.execution.*`, so interactive `/compact`
/// must await compaction events rather than `stream_turn`.
pub(in crate::run) async fn wait_compaction(
    host: &TerminalHost,
    session_id: &str,
    rx: &mut broadcast::Receiver<Arc<EventEnvelope>>,
    inbox_id: &str,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + RESYNC_BUDGET;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            let _ = host.runtime.interrupt(session_id).await;
            eprintln!("\n\x1b[33m[interrupted]\x1b[0m");
            bail!("compaction interrupted by user");
        }
        result = wait_compaction_on_bus(
            host.services.store.as_ref(),
            session_id,
            rx,
            inbox_id,
            deadline,
        ) => result,
    }
}

pub(super) async fn wait_compaction_on_bus(
    store: &Store,
    session_id: &str,
    rx: &mut broadcast::Receiver<Arc<EventEnvelope>>,
    inbox_id: &str,
    deadline: Instant,
) -> anyhow::Result<()> {
    loop {
        if let Some(result) = settled_compaction_in_store(store, session_id, inbox_id).await? {
            return result;
        }
        let now = Instant::now();
        if now >= deadline {
            bail!("timed out waiting for compaction {inbox_id} to complete");
        }
        let poll_until = (now + Duration::from_millis(250)).min(deadline);
        tokio::select! {
            recv = rx.recv() => match recv {
                Ok(envelope) => {
                    let event_session = envelope
                        .data
                        .get("sessionID")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if event_session != session_id {
                        continue;
                    }
                    let event_inbox = envelope.data.get("inboxID").and_then(Value::as_str);
                    if event_inbox != Some(inbox_id) {
                        continue;
                    }
                    match envelope.kind.as_str() {
                        "session.compaction.ended" => return Ok(()),
                        "session.compaction.failed" => {
                            let message = envelope
                                .data
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("compaction failed");
                            bail!("{message}");
                        }
                        _ => {}
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        session = %session_id,
                        inbox_id = %inbox_id,
                        skipped,
                        "event stream lagged while waiting for compaction; checking store"
                    );
                    if let Some(result) =
                        settled_compaction_in_store(store, session_id, inbox_id).await?
                    {
                        return result;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    if let Some(result) =
                        settled_compaction_in_store(store, session_id, inbox_id).await?
                    {
                        return result;
                    }
                    bail!("event stream closed before compaction {inbox_id} settled");
                }
            },
            () = sleep_until(poll_until) => {}
        }
    }
}

async fn settled_compaction_in_store(
    store: &Store,
    session_id: &str,
    inbox_id: &str,
) -> anyhow::Result<Option<anyhow::Result<()>>> {
    let mut cursor: Option<String> = None;
    loop {
        let page = store
            .list_messages(escape_store::MessageQuery {
                session_id: session_id.to_owned(),
                limit: 200,
                order: escape_store::Order::Desc,
                cursor,
                kind: Some("compaction".to_owned()),
            })
            .await
            .with_context(|| format!("read compaction messages for {session_id}"))?;
        for message in page.items {
            let matches_inbox = message.get("inboxID").and_then(Value::as_str) == Some(inbox_id);
            if !matches_inbox {
                continue;
            }
            match message.get("status").and_then(Value::as_str) {
                Some("completed") => return Ok(Some(Ok(()))),
                Some("failed") => {
                    let err = message
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("compaction failed");
                    return Ok(Some(Err(anyhow::anyhow!("{err}"))));
                }
                _ => {}
            }
        }
        cursor = page.cursor.next;
        if cursor.is_none() {
            return Ok(None);
        }
    }
}

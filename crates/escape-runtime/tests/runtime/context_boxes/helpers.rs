//! Shared helpers for the context-box integration tests: tool invocation,
//! compaction settling and child-session wakeups.

use std::sync::Arc;
use std::time::Instant;

use escape_runtime::BoxTools;
use escape_store::{Delivery, NewInbox};
use escape_tools::Tool;
use serde_json::{Value, json};

use crate::support::*;

pub(super) fn box_tool(harness: &Harness, name: &str) -> Arc<dyn Tool> {
    BoxTools::new(harness.runtime.clone())
        .registry()
        .get(name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} is registered"))
}

pub(super) async fn run_tool(
    harness: &Harness,
    session: &str,
    name: &str,
    input: Value,
) -> Result<String, escape_tools::ToolError> {
    let result = box_tool(harness, name)
        .execute(&tool_context(harness, session), input)
        .await?;
    Ok(result.output.unwrap_or_default())
}

/// Waits until the session has no inbox rows, holds exactly `expected` settled
/// compaction rows, and published the matching terminal compaction events.
/// Returns those rows.
///
/// The count is required, not merely checked afterwards: the runner consumes
/// the queued compaction item *before* it writes the compaction message, so an
/// intermediate state with zero rows and an empty inbox is legitimate. Only an
/// explicit count makes that state distinguishable from completion, and it also
/// turns a duplicate row into a timeout instead of a silent extra row.
///
/// Waiting for the terminal event is part of settling, not an optional extra:
/// the compaction writes its completed row first, then expires temporary boxes,
/// and only then publishes `session.compaction.ended` (see
/// `turn/compaction.rs`). A helper that returned at the row therefore let a
/// caller observe a temporary box that had not been expired yet. The event is
/// published last, so requiring it proves the expiry write already happened.
pub(super) async fn wait_compaction(harness: &Harness, expected: usize) -> Vec<Value> {
    let deadline = Instant::now() + EVENT_WAIT;
    let rows: Vec<Value> = loop {
        let rows: Vec<Value> = harness
            .messages()
            .await
            .into_iter()
            .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
            .collect();
        let settled = rows.len() == expected
            && rows.iter().all(|row| {
                matches!(
                    row.get("status").and_then(Value::as_str),
                    Some("completed" | "failed")
                )
            });
        if settled && harness.inbox().await.is_empty() {
            break rows;
        }
        let inbox = harness.inbox().await;
        assert!(
            Instant::now() < deadline,
            "timed out after {EVENT_WAIT:?} waiting for {expected} settled compaction \
             row(s) and an empty inbox; saw {} row(s) {rows:?} and {} inbox row(s) {inbox:?}",
            rows.len(),
            inbox.len()
        );
        tokio::time::sleep(POLL).await;
    };
    let completed = rows
        .iter()
        .filter(|row| row.get("status").and_then(Value::as_str) == Some("completed"))
        .count();
    harness
        .wait_for_events("session.compaction.ended", completed)
        .await;
    harness
        .wait_for_events("session.compaction.failed", expected - completed)
        .await;
    rows
}

/// Alias kept for call sites that also assert on the sink.
///
/// `wait_compaction` now waits for the terminal event unconditionally, so this
/// only documents intent; it must stay a thin wrapper, never a weaker path.
pub(super) async fn wait_compaction_and_events(harness: &Harness, expected: usize) -> Vec<Value> {
    wait_compaction(harness, expected).await
}

pub(super) async fn enqueue_compaction(harness: &Harness) {
    harness
        .store
        .enqueue(NewInbox {
            id: escape_types::MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "compaction".to_owned(),
            payload: json!({
                "time": {"created": escape_types::now_millis()},
                "status": "pending",
                "reason": "manual"
            }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("compaction enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
}

pub(super) async fn wake_child_prompt(harness: &Harness, child: &str, text: &str) {
    let msg = NewInbox {
        id: escape_types::MessageId::new().into_inner(),
        session_id: child.to_owned(),
        kind: "user".to_owned(),
        payload: json!({"text": text, "time": {"created": escape_types::now_millis()}}),
        delivery: Delivery::Steer,
    };
    harness.store.enqueue(msg).await.expect("enqueue child");
    harness.runtime.notify(child).await.expect("notify child");
    harness
        .runtime
        .wait_idle(child, IDLE_WAIT)
        .await
        .expect("child idle");
}

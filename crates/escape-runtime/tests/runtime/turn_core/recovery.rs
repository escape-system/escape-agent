//! Runtime restart recovery: stale rows, running compactions, idempotency,
//! queued rows, and prior context.

use std::sync::Arc;

use escape_llm::LlmEvent;
use escape_store::{Delivery, NewMessage};
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn reopened_runtime_sees_prior_context() {
    let harness = Harness::new(
        vec![text_script("one"), text_script("two")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("first prompt").await;
    harness.runtime.shutdown().await;

    let reopened = harness.restart();
    harness.enqueue("second prompt").await;
    reopened.notify(&harness.session).await.expect("notify");
    reopened
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2);
    let texts: Vec<String> = requests[1]
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(escape_llm::ContentPart::as_text)
        .map(str::to_owned)
        .collect();
    assert!(texts.iter().any(|text| text == "first prompt"));
    assert!(texts.iter().any(|text| text == "one"));
    assert!(texts.iter().any(|text| text == "second prompt"));
}

#[tokio::test]
async fn crash_recovery_repairs_rows_and_wakes_inbox() {
    let harness = Harness::new(
        vec![text_script("recovered")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_stale".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{
                    "type": "tool",
                    "id": "call_stale",
                    "name": "read",
                    "state": {"status": "running", "input": {"path": "hello.txt"}},
                    "time": {"created": now}
                }]
            }),
            time_created: now,
        })
        .await
        .expect("stale assistant");
    harness.enqueue("after the crash").await;

    harness.runtime.start().await.expect("start");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let stale = harness
        .store
        .get_message(&harness.session, "msg_stale")
        .await
        .expect("read stale")
        .expect("stale exists");
    assert_eq!(stale["finish"], "error");
    assert_eq!(stale["error"]["type"], "MessageAbortedError");
    assert!(stale["time"]["completed"].is_i64());
    assert_eq!(stale["content"][0]["state"]["status"], "error");
    assert_eq!(
        stale["content"][0]["state"]["error"]["type"],
        "ToolAbortedError"
    );

    let interrupted = harness.sink.data("session.execution.interrupted");
    assert_eq!(interrupted[0]["reason"], "shutdown");
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 1);
    assert!(harness.work.join("hello.txt").exists());
}

#[tokio::test]
async fn recovery_fails_a_running_compaction_and_preserves_its_reason() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_running_compaction".to_owned(),
            session_id: harness.session.clone(),
            kind: "compaction".to_owned(),
            data: json!({
                "time": {"created": now},
                "status": "running",
                "reason": "auto",
                "summary": "",
                "keepID": "msg_trigger"
            }),
            time_created: now,
        })
        .await
        .expect("running compaction");

    harness.runtime.start().await.expect("start");
    let repaired = harness
        .store
        .get_message(&harness.session, "msg_running_compaction")
        .await
        .expect("read compaction")
        .expect("compaction exists");
    assert_eq!(repaired["status"], "failed");
    assert_eq!(
        repaired["reason"], "auto",
        "recovery keeps the compaction reason"
    );
    assert_eq!(repaired["error"]["type"], "CompactionAbortedError");
    assert!(
        repaired["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("restarted")),
        "the abort error explains the restart: {}",
        repaired["error"]["message"]
    );
    let interrupted = harness.sink.data("session.execution.interrupted");
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0]["reason"], "shutdown");
    assert_eq!(
        harness.model.calls(),
        0,
        "recovery must not run the compaction summary"
    );

    // A second boot finds the row already failed and stays quiet.
    let second = harness.restart();
    second.start().await.expect("second start");
    assert_eq!(
        harness.sink.data("session.execution.interrupted").len(),
        1,
        "the interrupted event is not republished"
    );
    assert_eq!(harness.model.calls(), 0);

    // Gap 4: the failed status commits, then exactly one durable
    // `session.compaction.failed` names that row. Recovery used to flip the
    // status silently, so a reloading client never saw the terminal.
    let failed = harness.sink.data("session.compaction.failed");
    assert_eq!(failed.len(), 1, "exactly one compaction.failed: {failed:?}");
    assert_eq!(failed[0]["reason"], "auto");
    assert_eq!(failed[0]["inputID"], "msg_running_compaction");
    assert_eq!(failed[0]["error"]["type"], "CompactionAbortedError");
}

#[tokio::test]
async fn recovery_is_idempotent_for_assistant_rows() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_partial_assistant".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{
                    "type": "tool",
                    "id": "call_running",
                    "name": "read",
                    "state": {"status": "running", "input": {"path": "hello.txt"}},
                    "time": {"created": now}
                }]
            }),
            time_created: now,
        })
        .await
        .expect("partial assistant");

    harness.runtime.start().await.expect("start");
    let repaired = harness
        .store
        .get_message(&harness.session, "msg_partial_assistant")
        .await
        .expect("read assistant")
        .expect("assistant exists");
    let completed = repaired["time"]["completed"].clone();
    assert!(completed.is_i64(), "recovery stamps completion: {repaired}");
    assert_eq!(repaired["finish"], "error");
    assert_eq!(repaired["error"]["type"], "MessageAbortedError");
    assert_eq!(harness.sink.data("session.execution.interrupted").len(), 1);

    let second = harness.restart();
    second.start().await.expect("second start");
    let again = harness
        .store
        .get_message(&harness.session, "msg_partial_assistant")
        .await
        .expect("read assistant again")
        .expect("assistant exists");
    assert_eq!(
        again["time"]["completed"], completed,
        "a second recovery must not restamp the completion time"
    );
    assert_eq!(again["error"]["type"], "MessageAbortedError");
    assert_eq!(
        harness.sink.data("session.execution.interrupted").len(),
        1,
        "the second boot publishes no new interrupted event"
    );
    assert_eq!(harness.model.calls(), 0);
}

#[tokio::test]
async fn shutdown_preserves_a_queued_row_for_the_restarted_runtime() {
    let harness = Harness::new(
        vec![
            Script::HangAfter(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: "partial".to_owned(),
                },
            ]),
            text_script("after the restart"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.enqueue("long answer").await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness.wait_for_event("session.text.delta").await;

    let queued = harness
        .enqueue_with("QUEUED_AFTER_RESTART: follow up", Delivery::Queue)
        .await;
    harness.runtime.shutdown().await;

    let restarted = harness.restart();
    restarted.start().await.expect("start after shutdown");
    restarted
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request_contains(request, "QUEUED_AFTER_RESTART"))
            .count(),
        1,
        "the queued row is delivered by exactly one provider request"
    );
    let messages = harness.messages().await;
    assert_eq!(
        messages
            .iter()
            .filter(|message| {
                message.get("type").and_then(Value::as_str) == Some("user")
                    && message
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.contains("QUEUED_AFTER_RESTART"))
            })
            .count(),
        1,
        "the queued row becomes exactly one user message"
    );
    assert_eq!(harness.delivery_count(&queued), 1);
    assert!(harness.inbox().await.is_empty());
    let interrupted = harness.sink.data("session.execution.interrupted");
    assert_eq!(interrupted.len(), 1);
    assert_eq!(interrupted[0]["reason"], "shutdown");
}

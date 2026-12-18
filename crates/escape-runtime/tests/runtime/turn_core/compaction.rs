//! Compaction thresholds, explicit ceilings and buffers, opt-out behavior,
//! kept-message selection, and stored rows.

use std::sync::Arc;

use escape_store::{Delivery, NewInbox};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn explicit_ceiling_guards_even_when_auto_is_false() {
    // 100k window -> computed ceiling 84k; the explicit 30k ceiling lowers it,
    // and the default buffer (max(8k, 10%)) puts the trigger at 20k. A ~25k
    // token prompt must compact even though `auto` is absent/false.
    let harness = Harness::new(
        vec![
            text_script("## Objective\nhandoff summary"),
            text_script("answer from the summary"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"ceiling_tokens": 30_000}}),
        None,
    )
    .await;
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "a".repeat(100_000)}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    assert_eq!(harness.model.calls(), 2, "summary then the real request");
    let messages = harness.messages().await;
    let compactions: Vec<&Value> = messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .collect();
    assert_eq!(compactions.len(), 1, "exactly one compaction row");
    assert_eq!(compactions[0]["status"], "completed");
    assert_eq!(
        compactions[0]["reason"], "auto",
        "the wire reason stays `auto` for the internal `guard` path"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn buffer_moves_the_trigger_earlier() {
    // Same transcript and explicit 50k ceiling; only the buffer differs.
    // trigger = 50k - buffer: 42k (no compaction) vs 10k (compaction).
    let text = "a".repeat(60_000);

    let small = Harness::new(
        vec![text_script("answer")],
        Arc::new(AllowAll),
        json!({"compaction": {"ceiling_tokens": 50_000, "buffer": 8_000}}),
        None,
    )
    .await;
    small
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: small.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": text}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    small.runtime.notify(&small.session).await.expect("notify");
    small
        .runtime
        .wait_idle(&small.session, IDLE_WAIT)
        .await
        .expect("idle");
    assert_eq!(
        small.model.calls(),
        1,
        "a small buffer keeps the trigger above the estimate"
    );
    assert!(
        !small
            .messages()
            .await
            .iter()
            .any(|message| message.get("type").and_then(Value::as_str) == Some("compaction")),
        "no compaction row below the trigger"
    );

    let large = Harness::new(
        vec![
            text_script("## Objective\nhandoff summary"),
            text_script("answer from the summary"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"ceiling_tokens": 50_000, "buffer": 40_000}}),
        None,
    )
    .await;
    large
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: large.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": text}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    large.runtime.notify(&large.session).await.expect("notify");
    large
        .runtime
        .wait_idle(&large.session, IDLE_WAIT)
        .await
        .expect("idle");
    assert_eq!(
        large.model.calls(),
        2,
        "a large buffer lowers the trigger below the estimate"
    );
    assert_eq!(
        large
            .messages()
            .await
            .iter()
            .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
            .count(),
        1,
        "exactly one compaction row above the trigger"
    );
}

#[tokio::test]
async fn oversized_context_compacts_before_the_request() {
    let harness = Harness::new(
        vec![
            text_script("## Objective\nhandoff summary"),
            text_script("answer from the summary"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"auto": true}}),
        None,
    )
    .await;
    // The fixture context window is 100k, so the 85k-token ceiling needs a
    // transcript above roughly 340k characters.
    let huge = "a".repeat(360_000);
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": huge}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    assert_eq!(harness.model.calls(), 2);
    let requests = harness.model.requests();
    assert!(
        !requests[0].tools.is_empty(),
        "compaction preserves tool definitions and system prefix for KV cache reuse"
    );
    assert_eq!(requests[0].tools, requests[1].tools);
    assert_eq!(requests[0].system, requests[1].system);
    assert_eq!(requests[0].options.tool_choice.as_deref(), Some("none"));
    let summary_seen = requests[1].messages.iter().any(|message| {
        message.content.iter().any(|part| {
            part.as_text()
                .is_some_and(|text| text.contains("handoff summary"))
        })
    });
    assert!(summary_seen);

    let messages = harness.messages().await;
    let compaction = messages
        .iter()
        .find(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .expect("compaction row");
    assert_eq!(compaction["status"], "completed");
    assert!(compaction["summary"].as_str().unwrap().contains("handoff"));
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn auto_false_writes_no_compaction_row() {
    let harness = Harness::new(
        vec![
            text_script("## Objective\nhandoff summary"),
            text_script("answer"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "a".repeat(360_000)}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let messages = harness.messages().await;
    assert!(
        !messages
            .iter()
            .any(|message| message.get("type").and_then(Value::as_str) == Some("compaction")),
        "auto:false must not write a compaction row"
    );
    assert_eq!(harness.model.calls(), 1, "no summary request without auto");
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn auto_compaction_records_reason_auto() {
    let harness = Harness::new(
        vec![
            text_script("## Objective\nhandoff summary"),
            text_script("answer from the summary"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"auto": true}}),
        None,
    )
    .await;
    let trigger = MessageId::new().into_inner();
    // The fixture context window is 100k, so the 85k-token ceiling needs a
    // transcript above roughly 340k characters.
    harness
        .store
        .enqueue(NewInbox {
            id: trigger.clone(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "a".repeat(360_000)}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    assert_eq!(harness.model.calls(), 2, "summary then the real request");
    let messages = harness.messages().await;
    let compaction = messages
        .iter()
        .find(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .expect("compaction row");
    assert_eq!(compaction["status"], "completed");
    assert_eq!(compaction["reason"], "auto");
    assert_eq!(
        compaction["keepID"], trigger,
        "the huge triggering prompt is kept verbatim"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn compaction_does_not_keep_oversized_assistant_message_as_keep_id() {
    let harness = Harness::new(
        vec![
            text_script("## Objective\nhandoff summary"),
            text_script("answer after summarizing huge assistant step"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"auto": true}}),
        None,
    )
    .await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(escape_store::NewMessage {
            id: "msg_user_before".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"time": {"created": now}, "text": "inspect output"}),
            time_created: now,
        })
        .await
        .expect("append user");
    // An assistant message whose tool output alone exceeds both `keep_tokens`
    // (15k) and the compaction trigger (75k) must be summarized by compaction,
    // never preserved verbatim as `keepID`.
    harness
        .store
        .append_message(escape_store::NewMessage {
            id: "msg_huge_assistant".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now, "streamed": now, "completed": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "finish": "tool-calls",
                "content": [{
                    "type": "tool",
                    "id": "call_huge",
                    "name": "read",
                    "executed": true,
                    "state": {
                        "status": "completed",
                        "input": {"filePath": "huge.txt"},
                        "content": [{"type": "text", "text": "x".repeat(360_000)}]
                    },
                    "time": {"created": now, "ran": now, "completed": now}
                }]
            }),
            time_created: now + 1,
        })
        .await
        .expect("append huge assistant");

    harness.prompt("continue").await;

    let messages = harness.messages().await;
    let compaction = messages
        .iter()
        .find(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .expect("compaction row");
    assert_eq!(compaction["status"], "completed");
    assert_ne!(
        compaction["keepID"], "msg_huge_assistant",
        "oversized assistant message must not be kept as keepID across compaction"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn small_context_writes_no_compaction_row() {
    let harness = Harness::new(vec![text_script("ok")], Arc::new(AllowAll), json!({}), None).await;
    harness.prompt("a short prompt").await;

    assert_eq!(harness.model.calls(), 1);
    let messages = harness.messages().await;
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
            .count(),
        0,
        "a small context stays uncompacted"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

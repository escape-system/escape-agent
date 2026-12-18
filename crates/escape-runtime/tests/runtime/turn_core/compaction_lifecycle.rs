//! Durable compaction lifecycle events, overflow refunds, and post-compaction
//! estimate tracking.

use std::sync::Arc;

use escape_llm::LlmEvent;
use escape_store::{Delivery, NewInbox, NewMessage};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn auto_compaction_publishes_durable_lifecycle_events() {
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

    let logged = harness
        .store
        .events_after(&harness.session, 0, 1_000)
        .await
        .expect("event log");
    let started = logged
        .iter()
        .find(|event| event.kind == "session.compaction.started")
        .expect("durable session.compaction.started persisted");
    let ended = logged
        .iter()
        .find(|event| event.kind == "session.compaction.ended")
        .expect("durable session.compaction.ended persisted");
    assert!(
        started.seq < ended.seq,
        "started commits before ended: {} < {}",
        started.seq,
        ended.seq
    );
    assert_eq!(started.version, 1);
    assert_eq!(ended.version, 1);
    assert_eq!(started.data["sessionID"], harness.session);
    assert_eq!(ended.data["sessionID"], harness.session);
    assert_eq!(started.data["reason"], "auto");
    assert_eq!(ended.data["reason"], "auto");

    // The started event names the compaction message whose row was inserted
    // before it was published.
    let compaction_id = harness
        .messages()
        .await
        .iter()
        .find(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .and_then(|message| message.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .expect("compaction row");
    assert_eq!(started.data["inputID"], compaction_id);
    assert_eq!(
        ended.data["text"], "## Objective\nhandoff summary",
        "ended carries the stored summary"
    );
    assert!(
        !started.data.to_string().contains("null"),
        "started omits its optional inputID when absent and never emits null: {}",
        started.data
    );

    // Published only after commit: every durable envelope carries the seq that
    // the log allocated for the same event id.
    for (kind, stored) in [
        ("session.compaction.started", started),
        ("session.compaction.ended", ended),
    ] {
        let envelope = harness
            .sink
            .events
            .lock()
            .expect("events")
            .iter()
            .find(|event| event.kind == kind && event.id.as_str() == stored.id)
            .cloned()
            .unwrap_or_else(|| panic!("{kind} published"));
        let durable = envelope.durable.expect("compaction events are durable");
        assert_eq!(
            durable.seq, stored.seq,
            "{kind} publishes its committed seq"
        );
    }
}

#[tokio::test]
async fn overflow_compaction_refunds_cost_budget_reservation() {
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: escape_llm::FailureKind::InvalidRequest,
                message: "maximum context length exceeded".to_owned(),
            },
            text_script("## Objective\ncompacted summary"),
            text_script("recovered cleanly with refunded budget"),
        ],
        Arc::new(AllowAll),
        json!({
            "compaction": { "auto": true },
            // 500 micro-cents (<= 1000 reserve step) so without an explicit
            // overflow refund `remaining_uc()` hits 0 and the retry aborts.
            "models": { "cost_budget_usd": 0.0005 }
        }),
        None,
    )
    .await;

    harness
        .prompt("compact on overflow without losing budget")
        .await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "turn must recover after overflow compaction instead of failing with BudgetError: {:?}",
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 3);
}

#[tokio::test]
async fn auto_compaction_tracks_post_compaction_estimate_for_second_compaction() {
    let harness = Harness::new(
        vec![
            text_script("## Objective\nfirst compacted summary"),
            Script::Events(vec![
                LlmEvent::ToolCall {
                    id: "call_read_1".to_owned(),
                    name: "read".to_owned(),
                    input: json!({
                        "path": "chunk1.txt",
                        "limit": 500,
                        "expectation": expectation(),
                    }),
                },
                LlmEvent::ToolCall {
                    id: "call_read_2".to_owned(),
                    name: "read".to_owned(),
                    input: json!({
                        "path": "chunk2.txt",
                        "limit": 500,
                        "expectation": expectation(),
                    }),
                },
                LlmEvent::Finish {
                    reason: "tool_calls".to_owned(),
                    usage: escape_llm::Usage::default(),
                },
            ]),
            text_script("## Objective\nsecond compacted summary"),
            text_script("done after second auto-compaction"),
        ],
        Arc::new(AllowAll),
        json!({
            "compaction": {
                "auto": true,
                "ceiling_tokens": 10_000,
                "buffer": 1_000,
                "keep": { "tokens": 100 }
            }
        }),
        None,
    )
    .await;

    // Each file is ~20 KB (~5,000 tokens); reading both adds ~10,000 tokens,
    // crossing the 9,000-token trigger while staying far below the seeded
    // ~24,000-token pre-compaction context. Only a post-compaction anchor allows
    // the second auto-compaction to trigger.
    let line = format!("{}\n", "x".repeat(79));
    let file_body = line.repeat(260);
    std::fs::write(harness.work.join("chunk1.txt"), &file_body).expect("chunk1");
    std::fs::write(harness.work.join("chunk2.txt"), &file_body).expect("chunk2");

    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_seed_u1".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"time": {"created": now}, "text": "a".repeat(48_000)}),
            time_created: now,
        })
        .await
        .expect("seed user");
    harness
        .store
        .append_message(NewMessage {
            id: "msg_seed_a1".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now + 1},
                "content": [{"type": "text", "text": "b".repeat(48_000)}]
            }),
            time_created: now + 1,
        })
        .await
        .expect("seed assistant");

    harness.prompt("continue").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected turn to finish cleanly: {:?}",
        harness.sink.kinds()
    );
    assert_eq!(
        harness.sink.count("session.compaction.ended"),
        2,
        "second threshold compaction must fire against the post-compaction estimate: {:?}",
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 4);
}

//! Late steers that miss the final stream and steered compaction ordering at a
//! step boundary.

use std::sync::Arc;

use escape_store::Delivery;
use serde_json::json;
use tokio::sync::Notify;

use crate::support::*;

#[tokio::test]
async fn steer_arriving_during_the_final_stream_waits_for_the_next_execution() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Echo {
                gate: Some(Arc::clone(&gate)),
                needle: "LATE_STEER".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "LATE_STEER".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("single step").await;
    assert_eq!(harness.next_started().await, 0);

    // The turn has no step boundary left, so this row cannot join it.
    let late = harness
        .enqueue("synthetic", "LATE_STEER: arrived too late", Delivery::Steer)
        .await;
    gate.notify_one();
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        2,
        "the finished turn plus one follow-up execution"
    );
    assert!(
        !contains_text(&requests[0], "LATE_STEER"),
        "the finished stream cannot see the late steer"
    );
    assert!(
        contains_text(&requests[1], "LATE_STEER"),
        "the next execution delivers the late steer"
    );

    let messages = harness.messages().await;
    let assistants = of_type(&messages, "assistant");
    assert_eq!(assistants.len(), 2);
    assert!(message_text(assistants[0]).contains("without LATE_STEER"));
    assert!(message_text(assistants[1]).contains("mentions LATE_STEER"));
    assert_eq!(harness.delivery_count(&late), 1, "delivered exactly once");
    assert!(harness.inbox().await.is_empty());
}

#[tokio::test]
async fn steered_compaction_runs_at_step_boundary_before_steered_prompt() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: Some(Arc::clone(&gate)),
                calls: vec![call("call_read", "read", json!({"path": "hello.txt"}))],
            },
            Step::Text {
                text: "## Objective\nSTEP_BOUNDARY_SUMMARY".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "FOLLOWUP_STEER".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start multi-step work").await;
    assert_eq!(
        harness.next_started().await,
        0,
        "the first step holds the gate"
    );

    // Enqueue a steered prompt BEFORE a steered compaction: at the step
    // boundary, steered compaction must still run first so the promoted steer
    // stays verbatim after the summary.
    let steer_prompt = harness
        .enqueue("user", "FOLLOWUP_STEER: run after summary", Delivery::Steer)
        .await;
    let compact_id = escape_types::MessageId::new().into_inner();
    harness
        .store
        .enqueue(escape_store::NewInbox {
            id: compact_id.clone(),
            session_id: harness.session.clone(),
            kind: "compaction".to_owned(),
            payload: json!({
                "status": "pending",
                "reason": "manual",
                "note": "boundary handoff focus"
            }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue steered compaction");

    gate.notify_one();
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "step 1 tool call -> boundary compaction -> step 2 resumed with summary + steer"
    );
    assert!(
        contains_text(&requests[1], "boundary handoff focus"),
        "request 1 must be the boundary compaction with the caller note"
    );
    assert!(
        contains_text(&requests[2], "STEP_BOUNDARY_SUMMARY"),
        "step 2 must include the boundary compaction summary"
    );
    assert!(
        contains_text(&requests[2], "FOLLOWUP_STEER"),
        "step 2 must include the promoted steer after compaction"
    );

    let step2_texts: Vec<String> = requests[2]
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|p| p.as_text().map(str::to_owned))
        .collect();
    let summary_idx = step2_texts
        .iter()
        .position(|t| t.contains("STEP_BOUNDARY_SUMMARY"))
        .expect("summary in step 2");
    let steer_idx = step2_texts
        .iter()
        .position(|t| t.contains("FOLLOWUP_STEER"))
        .expect("steer in step 2");
    assert!(
        summary_idx < steer_idx,
        "compaction summary must precede the promoted steer in {step2_texts:?}"
    );

    let messages = harness.messages().await;
    assert_eq!(of_type(&messages, "compaction").len(), 1);
    assert_eq!(of_type(&messages, "compaction")[0]["status"], "completed");
    assert_eq!(harness.delivery_count(&steer_prompt), 1);
    assert_eq!(harness.delivery_count(&compact_id), 1);
    assert!(harness.inbox().await.is_empty());
}

//! Steer rows promote at the next step boundary; host-materialized doorbells
//! are consumed exactly once.

use std::sync::Arc;

use escape_store::{Delivery, NewMessage};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::support::*;

#[tokio::test]
async fn steer_row_is_promoted_at_the_next_step_boundary() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: Some(Arc::clone(&gate)),
                calls: vec![call("call_read", "read", json!({"path": "hello.txt"}))],
            },
            Step::Echo {
                gate: None,
                needle: "SYNTHETIC_STEER".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start the turn").await;
    assert_eq!(
        harness.next_started().await,
        0,
        "the first step holds the gate"
    );

    let steer = harness
        .enqueue(
            "synthetic",
            "SYNTHETIC_STEER: the child finished",
            Delivery::Steer,
        )
        .await;
    gate.notify_one();
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2, "one provider call per step");
    assert!(
        !contains_text(&requests[0], "SYNTHETIC_STEER"),
        "the steer cannot precede its enqueue"
    );
    assert!(
        contains_text(&requests[1], "SYNTHETIC_STEER"),
        "step two must carry the promoted steer"
    );

    let messages = harness.messages().await;
    let assistants = of_type(&messages, "assistant");
    assert_eq!(assistants.len(), 2);
    assert!(
        message_text(assistants[1]).contains("mentions SYNTHETIC_STEER"),
        "the final answer references the promoted note: {}",
        message_text(assistants[1])
    );
    assert_eq!(
        of_type(&messages, "synthetic").len(),
        1,
        "the steer becomes exactly one message"
    );

    let delivered = harness.delivery_count(&steer);
    assert_eq!(delivered, 1, "one delivery event for the steer");
    assert!(harness.inbox().await.is_empty(), "the inbox drained");
}

#[tokio::test]
async fn two_steers_at_one_step_boundary_promote_in_fifo_order() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: Some(Arc::clone(&gate)),
                calls: vec![call("call_read", "read", json!({"path": "hello.txt"}))],
            },
            Step::Echo {
                gate: None,
                needle: "STEER_TWO".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start the turn").await;
    assert_eq!(harness.next_started().await, 0);

    let first = harness
        .enqueue("synthetic", "STEER_ONE: first child", Delivery::Steer)
        .await;
    let second = harness
        .enqueue("synthetic", "STEER_TWO: second child", Delivery::Steer)
        .await;
    gate.notify_one();
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2, "one provider call per step");
    let boundary = request_text(&requests[1]);
    let one = boundary.find("STEER_ONE").expect("first steer promoted");
    let two = boundary.find("STEER_TWO").expect("second steer promoted");
    assert!(
        one < two,
        "the boundary preserves enqueue order: {boundary}"
    );

    let messages = harness.messages().await;
    assert_eq!(
        of_type(&messages, "synthetic").len(),
        2,
        "each steer becomes exactly one message"
    );
    assert_eq!(harness.delivery_count(&first), 1, "first delivery once");
    assert_eq!(harness.delivery_count(&second), 1, "second delivery once");
    assert!(harness.inbox().await.is_empty(), "the inbox drained");
}

#[tokio::test]
async fn host_materialized_steer_doorbell_is_consumed_once() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: Some(Arc::clone(&gate)),
                calls: vec![call("call_read", "read", json!({"path": "hello.txt"}))],
            },
            Step::Echo {
                gate: None,
                needle: "HOST_STEER".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start the turn").await;
    assert_eq!(harness.next_started().await, 0);

    // The host writes the durable message and leaves the inbox row as a
    // doorbell, the same shape the prompt route uses for steer admission.
    let id = harness
        .enqueue("synthetic", "HOST_STEER: host wrote it", Delivery::Steer)
        .await;
    harness
        .store
        .append_message(NewMessage {
            id: id.clone(),
            session_id: harness.session.clone(),
            kind: "synthetic".to_owned(),
            data: json!({
                "text": "HOST_STEER: host wrote it",
                "time": {"created": escape_types::now_millis()}
            }),
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("host message");
    gate.notify_one();
    harness.idle().await;

    let messages = harness.messages().await;
    let matching: Vec<&Value> = messages
        .iter()
        .filter(|message| message.get("id").and_then(Value::as_str) == Some(id.as_str()))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "the doorbell must not duplicate the host message"
    );
    assert_eq!(
        of_type(&messages, "synthetic").len(),
        1,
        "the host-written synthetic is the only one"
    );
    assert_eq!(
        harness.delivery_count(&id),
        1,
        "consuming the doorbell publishes exactly one delivery event"
    );
    assert!(
        harness.inbox().await.is_empty(),
        "the doorbell was consumed"
    );
}

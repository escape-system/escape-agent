//! Queue rows wait for the next execution instead of joining a running turn.

use std::sync::Arc;

use escape_store::Delivery;
use serde_json::json;
use tokio::sync::Notify;

use crate::support::*;

#[tokio::test]
async fn queue_rows_execute_in_fifo_order_after_the_turn() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Echo {
                gate: Some(Arc::clone(&gate)),
                needle: "RUNNING_TURN".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "QUEUE_ONE".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "QUEUE_TWO".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("RUNNING_TURN: start").await;
    assert_eq!(harness.next_started().await, 0);

    let first = harness
        .enqueue("user", "QUEUE_ONE: first queued", Delivery::Queue)
        .await;
    let second = harness
        .enqueue("user", "QUEUE_TWO: second queued", Delivery::Queue)
        .await;
    gate.notify_one();
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "the running turn plus one execution per queue row"
    );
    assert!(contains_text(&requests[0], "RUNNING_TURN"));
    assert!(
        !contains_text(&requests[0], "QUEUE_ONE") && !contains_text(&requests[0], "QUEUE_TWO"),
        "queue rows never join the running turn"
    );
    assert!(
        contains_text(&requests[1], "QUEUE_ONE") && !contains_text(&requests[1], "QUEUE_TWO"),
        "the first queued execution runs first and cannot see the second row"
    );
    assert!(
        contains_text(&requests[2], "QUEUE_TWO"),
        "the second queued execution follows"
    );

    let messages = harness.messages().await;
    let users = of_type(&messages, "user");
    for needle in ["QUEUE_ONE", "QUEUE_TWO"] {
        assert_eq!(
            users
                .iter()
                .filter(|message| message_text(message).contains(needle))
                .count(),
            1,
            "{needle} becomes exactly one user message"
        );
    }
    assert_eq!(harness.delivery_count(&first), 1);
    assert_eq!(harness.delivery_count(&second), 1);
    assert!(harness.inbox().await.is_empty());
}

#[tokio::test]
async fn queue_row_waits_for_the_next_execution() {
    let gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: Some(Arc::clone(&gate)),
                calls: vec![call("call_read", "read", json!({"path": "hello.txt"}))],
            },
            Step::Echo {
                gate: None,
                needle: "QUEUED_NOTE".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "QUEUED_NOTE".to_owned(),
            },
        ],
        json!({}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start the turn").await;
    assert_eq!(harness.next_started().await, 0);

    let queued = harness
        .enqueue("user", "QUEUED_NOTE: run after this turn", Delivery::Queue)
        .await;
    gate.notify_one();
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "two turn steps plus the queued execution"
    );
    assert!(
        !contains_text(&requests[0], "QUEUED_NOTE"),
        "a queue row is never promoted mid-turn"
    );
    assert!(
        !contains_text(&requests[1], "QUEUED_NOTE"),
        "the second step of the turn must not see the queue row"
    );
    assert!(
        contains_text(&requests[2], "QUEUED_NOTE"),
        "the next execution promotes the queue row"
    );

    let messages = harness.messages().await;
    let assistants = of_type(&messages, "assistant");
    assert_eq!(assistants.len(), 3, "two turn steps plus queued turn");
    assert!(
        message_text(assistants[1]).contains("without QUEUED_NOTE"),
        "the running turn finished without the queue row: {}",
        message_text(assistants[1])
    );
    assert!(
        message_text(assistants[2]).contains("mentions QUEUED_NOTE"),
        "the queued execution saw its own prompt"
    );
    assert_eq!(
        of_type(&messages, "user")
            .iter()
            .filter(|message| message_text(message).contains("QUEUED_NOTE"))
            .count(),
        1,
        "the queue row becomes exactly one user message"
    );
    assert_eq!(
        harness.delivery_count(&queued),
        1,
        "the queue row is delivered once, by the next execution"
    );
    assert!(harness.inbox().await.is_empty());
}

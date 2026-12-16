//! Background subagent completion delivery and explicit background spawns.

use std::sync::Arc;

use serde_json::json;
use tokio::sync::Notify;

use super::helpers::{WaitForDelivery, contains_any_text};
use crate::support::*;

#[tokio::test]
async fn background_subagent_completion_reaches_the_running_turn() {
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![
                    call(
                        "call_spawn",
                        "subagent",
                        json!({
                            "agent": "general",
                            "description": "quick child",
                            "prompt": "child work",
                            "background": true,
                        }),
                    ),
                    call("call_wait", "wait_for_delivery", json!({})),
                ],
            },
            Step::Text {
                text: "child done work".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "state=\"completed\"".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |store| {
            vec![Arc::new(WaitForDelivery {
                store: Arc::clone(store),
                needle: "<subagent".to_owned(),
            })]
        },
    )
    .await;

    harness.prompt("start").await;
    harness.idle().await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "parent step one, the background child, then parent step two"
    );
    assert!(
        contains_text(&requests[2], "<subagent")
            && contains_text(&requests[2], "state=\"completed\"")
            && contains_text(&requests[2], "child done work"),
        "the step after the spawn carries the completion envelope"
    );

    let messages = harness.messages().await;
    let assistants = of_type(&messages, "assistant");
    assert_eq!(assistants.len(), 2, "parent steps only");
    assert!(
        message_text(assistants[1]).contains("mentions state=\"completed\""),
        "the turn's final answer saw the completion: {}",
        message_text(assistants[1])
    );
    let synthetic = of_type(&messages, "synthetic");
    assert_eq!(
        synthetic.len(),
        1,
        "the completion is delivered exactly once"
    );
    assert!(message_text(synthetic[0]).contains("<subagent"));
    let synthetic_id = synthetic[0]["id"].as_str().expect("synthetic id");
    assert_eq!(
        harness.delivery_count(synthetic_id),
        1,
        "one delivery event for the completion"
    );
    assert_eq!(harness.model.calls(), 3);
    assert!(
        harness.inbox().await.is_empty(),
        "the completion was consumed mid-turn, not left for settle"
    );
}

#[tokio::test]
async fn explicit_background_spawn_ignores_a_background_request() {
    let child_gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![
                    call(
                        "call_spawn",
                        "subagent",
                        json!({
                            "agent": "general",
                            "description": "background child",
                            "prompt": "child work",
                            "background": true,
                        }),
                    ),
                    call("call_wait", "wait_for_delivery", json!({})),
                ],
            },
            Step::Echo {
                gate: Some(Arc::clone(&child_gate)),
                needle: "child work".to_owned(),
            },
            Step::Echo {
                gate: None,
                needle: "state=\"completed\"".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |store| {
            vec![Arc::new(WaitForDelivery {
                store: Arc::clone(store),
                needle: "<subagent".to_owned(),
            })]
        },
    )
    .await;

    harness.prompt("start").await;
    assert_eq!(harness.next_started().await, 0);
    assert_eq!(harness.next_started().await, 1, "the child is running");

    // The parent's step is blocked in `wait_for_delivery`, not in a subagent
    // wait; the request must not add a second watcher.
    assert!(
        harness
            .runtime
            .request_background(&harness.session)
            .expect("background request")
    );

    child_gate.notify_one();
    harness.idle().await;

    let messages = harness.messages().await;
    let synthetic = of_type(&messages, "synthetic");
    assert_eq!(
        synthetic.len(),
        1,
        "the explicit background spawn still delivers exactly once"
    );
    assert!(message_text(synthetic[0]).contains("state=\"completed\""));
    let requests = harness.model.requests();
    assert!(
        contains_any_text(&requests[2], "\"status\":\"running\""),
        "the background tool result is unchanged"
    );
}

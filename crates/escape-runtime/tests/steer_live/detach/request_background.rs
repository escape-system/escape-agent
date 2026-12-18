//! `request_background` behavior for running, idle, and already-detached
//! foreground executions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::Notify;

use super::helpers::contains_any_text;
use crate::support::*;

#[tokio::test]
async fn background_request_detaches_a_foreground_subagent_wait() {
    let child_gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![call(
                    "call_spawn",
                    "subagent",
                    json!({
                        "agent": "general",
                        "description": "slow child",
                        "prompt": "child work",
                        "background": false,
                    }),
                )],
            },
            Step::Echo {
                gate: Some(Arc::clone(&child_gate)),
                needle: "child work".to_owned(),
            },
            Step::Text {
                text: "parent continued".to_owned(),
            },
            Step::Text {
                text: "saw child completion".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start").await;
    assert_eq!(harness.next_started().await, 0, "the parent step starts");
    assert_eq!(
        harness.next_started().await,
        1,
        "the child is running while the parent waits"
    );

    let requested = Instant::now();
    assert!(
        harness
            .runtime
            .request_background(&harness.session)
            .expect("background request"),
        "the parent execution is running"
    );

    // The foreground wait must abandon within one poll tick and let the turn
    // continue, although the child is still gated.
    let next = tokio::time::timeout(Duration::from_secs(1), harness.next_started())
        .await
        .expect("the detach returned the parent's next step within 1s");
    assert_eq!(next, 2, "the parent turn continued to its next step");
    assert!(requested.elapsed() < Duration::from_secs(1));

    let requests = harness.model.requests();
    assert!(
        contains_any_text(&requests[2], "\"status\":\"running\""),
        "the tool result reports a running child: {:?}",
        requests[2].messages
    );

    child_gate.notify_one();
    let synthetic = harness.wait_for_synthetic("<subagent").await;
    harness.idle().await;

    assert!(
        message_text(&synthetic).contains("state=\"completed\"")
            && message_text(&synthetic).contains("mentions child work"),
        "the child finished on its own and delivered exactly once: {}",
        message_text(&synthetic)
    );
    let messages = harness.messages().await;
    let synthetic_messages = of_type(&messages, "synthetic");
    assert_eq!(
        synthetic_messages.len(),
        1,
        "exactly one completion reaches the parent"
    );
    let assistants = of_type(&messages, "assistant");
    assert!(
        assistants
            .iter()
            .any(|message| message_text(message).contains("parent continued")),
        "the detached turn finished without blocking"
    );
    assert!(
        assistants
            .iter()
            .any(|message| message_text(message).contains("saw child completion")),
        "the completion drove a later execution"
    );
}

#[tokio::test]
async fn background_request_on_an_idle_session_returns_false() {
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![call(
                    "spawn_one",
                    "subagent",
                    json!({
                        "agent": "general",
                        "description": "first child",
                        "prompt": "first work",
                        "background": false,
                    }),
                )],
            },
            Step::Text {
                text: "first child answer".to_owned(),
            },
            Step::Text {
                text: "first parent answer".to_owned(),
            },
            Step::Tools {
                gate: None,
                calls: vec![call(
                    "spawn_two",
                    "subagent",
                    json!({
                        "agent": "general",
                        "description": "second child",
                        "prompt": "second work",
                        "background": false,
                    }),
                )],
            },
            Step::Text {
                text: "second child answer".to_owned(),
            },
            Step::Text {
                text: "second parent answer".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |_| Vec::new(),
    )
    .await;

    // No actor exists yet.
    assert!(
        !harness
            .runtime
            .request_background(&harness.session)
            .expect("background request"),
        "an unknown session has nothing to detach"
    );

    harness.prompt("first").await;
    harness.idle().await;
    assert!(
        !harness
            .runtime
            .request_background(&harness.session)
            .expect("background request"),
        "an idle session has nothing to detach"
    );

    // The next execution must still wait for a foreground child.
    harness.prompt("second").await;
    harness.idle().await;

    let requests = harness.model.requests();
    assert!(
        contains_any_text(&requests[2], "state=\"completed\"")
            && contains_any_text(&requests[2], "first child answer"),
        "the first foreground wait returned the child's final text"
    );
    assert!(
        contains_any_text(&requests[5], "state=\"completed\"")
            && contains_any_text(&requests[5], "second child answer"),
        "the idle request did not corrupt the next execution"
    );
    let messages = harness.messages().await;
    assert!(
        of_type(&messages, "synthetic").is_empty(),
        "foreground completions are tool results, not synthetic messages"
    );
}

#[tokio::test]
async fn a_second_background_request_after_consumption_has_no_effect() {
    let child_gate = Arc::new(Notify::new());
    let parent_gate = Arc::new(Notify::new());
    let harness = Harness::new(
        vec![
            Step::Tools {
                gate: None,
                calls: vec![call(
                    "call_spawn",
                    "subagent",
                    json!({
                        "agent": "general",
                        "description": "slow child",
                        "prompt": "child work",
                        "background": false,
                    }),
                )],
            },
            Step::Echo {
                gate: Some(Arc::clone(&child_gate)),
                needle: "child work".to_owned(),
            },
            Step::Echo {
                gate: Some(Arc::clone(&parent_gate)),
                needle: "PARENT_SECOND_STEP".to_owned(),
            },
            Step::Text {
                text: "saw child completion".to_owned(),
            },
        ],
        json!({"subagents": {"background_default": false}}),
        |_| Vec::new(),
    )
    .await;

    harness.prompt("start").await;
    assert_eq!(harness.next_started().await, 0);
    assert_eq!(harness.next_started().await, 1);
    assert!(
        harness
            .runtime
            .request_background(&harness.session)
            .expect("background request")
    );

    // The parent is still running while its second step is gated.
    let next = tokio::time::timeout(Duration::from_secs(1), harness.next_started())
        .await
        .expect("the detach returned the parent's next step within 1s");
    assert_eq!(next, 2);
    assert!(
        !harness
            .runtime
            .request_background(&harness.session)
            .expect("second background request"),
        "a repeated detach with no foreground wait is idempotent"
    );

    parent_gate.notify_one();
    harness.idle().await;
    child_gate.notify_one();
    harness.wait_for_synthetic("<subagent").await;
    harness.idle().await;

    let messages = harness.messages().await;
    let synthetic = of_type(&messages, "synthetic");
    assert_eq!(
        synthetic.len(),
        1,
        "the second request did not spawn another watcher"
    );
    assert!(message_text(synthetic[0]).contains("state=\"completed\""));
    assert_eq!(
        harness.model.calls(),
        4,
        "spawn, child, parent step two, completion turn"
    );
}

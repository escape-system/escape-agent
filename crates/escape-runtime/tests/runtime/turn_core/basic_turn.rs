//! Core single-turn execution: persistence, streaming timestamps, credentials,
//! interruption, prompt materialization, and ordered prompt handling.

use std::sync::Arc;

use escape_llm::LlmEvent;
use escape_store::{NewCredential, NewMessage};
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn text_only_turn_persists_and_publishes() {
    let harness = Harness::new(
        vec![text_script("Hello from the model")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("hi").await;

    assert!(harness.sink.has("session.execution.started"));
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert!(harness.sink.has("session.step.started"));
    assert!(harness.sink.has("session.step.streamed"));
    assert!(harness.sink.has("session.step.ended"));
    assert_eq!(harness.sink.count("session.text.delta"), 1);
    assert!(harness.sink.has("session.text.ended"));
    assert!(harness.sink.has("session.usage.updated"));
    assert_eq!(
        harness.sink.count("session.step.stream_ended"),
        1,
        "one provider stream ended before the step settled"
    );

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    assert_eq!(assistants.len(), 1);
    assert_eq!(assistants[0]["content"][0]["type"], "text");
    assert_eq!(assistants[0]["content"][0]["text"], "Hello from the model");
    assert_eq!(assistants[0]["finish"], "stop");
    assert!(assistants[0]["time"]["completed"].is_i64());
    let streamed = assistants[0]["time"]["streamed"]
        .as_i64()
        .expect("streamed");
    let stream_ended = assistants[0]["time"]["streamEnded"]
        .as_i64()
        .expect("streamEnded");
    let completed = assistants[0]["time"]["completed"]
        .as_i64()
        .expect("completed");
    assert!(
        streamed <= stream_ended && stream_ended <= completed,
        "decode boundary must sit between TTFT and settlement: {streamed} <= {stream_ended} <= {completed}"
    );

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].system.len(), 2);
    assert!(requests[0].system[1].contains("<env>"));
    assert!(!requests[0].tools.is_empty());
    let read = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "read")
        .expect("read tool");
    let required = read.input_schema["required"].as_array().unwrap();
    assert!(required.iter().any(|value| value == "expectation"));
}

#[tokio::test]
async fn stream_ended_is_stamped_before_tool_execution() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("the file says hello"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("read hello").await;

    assert_eq!(
        harness.sink.count("session.step.stream_ended"),
        2,
        "each model request records its stream end: {:?}",
        harness.sink.kinds()
    );
    let kinds = harness.sink.kinds();
    let first_stream_end = kinds
        .iter()
        .position(|kind| kind == "session.step.stream_ended")
        .expect("stream ended event");
    let tool_success = kinds
        .iter()
        .position(|kind| kind == "session.tool.success")
        .expect("tool success event");
    assert!(
        first_stream_end < tool_success,
        "the stream end must be published before the tool executes: {kinds:?}"
    );

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    assert_eq!(assistants.len(), 2);
    for assistant in &assistants {
        let streamed = assistant["time"]["streamed"].as_i64().expect("streamed");
        let stream_ended = assistant["time"]["streamEnded"]
            .as_i64()
            .expect("streamEnded");
        let completed = assistant["time"]["completed"].as_i64().expect("completed");
        assert!(
            streamed <= stream_ended && stream_ended <= completed,
            "timestamps must be ordered: {assistant}"
        );
    }
}

#[tokio::test]
async fn stored_credentials_reach_the_provider_request() {
    let harness = Harness::new(
        vec![
            text_script("keyed"),
            text_script("unkeyed"),
            text_script("oauth"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness
        .store
        .create_credential(NewCredential {
            id: Some("cred_runtime".to_owned()),
            integration_id: "test".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "sk-stored"}),
            active: Some(true),
        })
        .await
        .expect("credential");
    harness.prompt("hi").await;
    assert_eq!(
        harness.model.requests()[0].options.api_key.as_deref(),
        Some("sk-stored")
    );

    harness
        .store
        .delete_credential("cred_runtime")
        .await
        .expect("delete");
    harness.prompt("again").await;
    let reqs = harness.model.requests();
    assert!(
        reqs.len() >= 2,
        "expected >=2 requests after second prompt, got {} (events={:?})",
        reqs.len(),
        harness.sink.kinds()
    );
    assert_eq!(reqs[1].options.api_key, None);

    harness
        .store
        .create_credential(NewCredential {
            id: Some("cred_oauth".to_owned()),
            integration_id: "test".to_owned(),
            label: None,
            value: json!({"type": "oauth", "access_token": "oauth-token"}),
            active: Some(true),
        })
        .await
        .expect("oauth credential");
    harness.prompt("oauth please").await;
    assert_eq!(
        harness.model.requests()[2].options.api_key.as_deref(),
        Some("oauth-token")
    );
}

#[tokio::test]
async fn interrupt_mid_stream_runs_the_finalizer() {
    let harness = Harness::new(
        vec![Script::HangAfter(vec![
            LlmEvent::StepStart,
            LlmEvent::TextStart,
            LlmEvent::TextDelta {
                delta: "partial".to_owned(),
            },
        ])],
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

    assert!(
        harness
            .runtime
            .interrupt(&harness.session)
            .await
            .expect("interrupt")
    );
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    assert!(harness.sink.has("session.text.ended"));
    assert!(harness.sink.has("session.step.failed"));
    assert!(harness.sink.has("session.execution.interrupted"));
    assert!(!harness.sink.has("session.execution.succeeded"));
    let interrupted = harness.sink.data("session.execution.interrupted");
    assert_eq!(interrupted[0]["reason"], "user");

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    assert_eq!(assistants[0]["error"]["type"], "MessageAbortedError");
    assert_eq!(assistants[0]["finish"], "error");
    assert!(assistants[0]["time"]["completed"].is_i64());
}

#[tokio::test]
async fn two_prompts_serialize() {
    let harness = Harness::new(
        vec![text_script("first"), text_script("second")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.enqueue("one").await;
    harness.enqueue("two").await;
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

    assert_eq!(harness.sink.count("session.execution.started"), 2);
    assert_eq!(harness.sink.count("session.execution.succeeded"), 2);
    assert_eq!(harness.model.calls(), 2);
    let messages = harness.messages().await;
    assert_eq!(assistants(&messages).len(), 2);
    let kinds = harness.sink.kinds();
    let starts: Vec<usize> = kinds
        .iter()
        .enumerate()
        .filter(|(_, kind)| *kind == "session.execution.started")
        .map(|(index, _)| index)
        .collect();
    let done: Vec<usize> = kinds
        .iter()
        .enumerate()
        .filter(|(_, kind)| *kind == "session.execution.succeeded")
        .map(|(index, _)| index)
        .collect();
    assert!(starts[0] < done[0]);
    assert!(done[0] < starts[1]);
    assert!(starts[1] < done[1]);
}

#[tokio::test]
async fn host_materialized_prompt_is_not_duplicated() {
    let harness = Harness::new(
        vec![text_script("answered")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let id = harness.enqueue("host wrote me").await;
    harness
        .store
        .append_message(NewMessage {
            id: id.clone(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"text": "host wrote me", "time": {"created": escape_types::now_millis()}}),
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("host message");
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
    let users: Vec<&Value> = messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("user"))
        .collect();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0]["id"], id);
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn rapid_sequential_prompts_never_return_early_from_wait_idle() {
    use std::time::Duration;

    let scripts = (0..5)
        .map(|i| delayed_text_script(&format!("reply {i}"), Duration::from_millis(10)))
        .collect();
    let harness = Harness::new(scripts, Arc::new(AllowAll), json!({}), None).await;

    for i in 0..5 {
        harness.prompt(&format!("turn {i}")).await;
        assert_eq!(
            harness.model.calls(),
            i + 1,
            "wait_idle returned before turn {i} completed (events={:?})",
            harness.sink.kinds()
        );
    }
    assert_eq!(harness.sink.count("session.execution.succeeded"), 5);
}

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::support::{
    Harness, assistants, call, expectation, text_script, tool_script, tool_states,
};

#[tokio::test]
async fn text_turn_completes_and_log_records_success() {
    let harness = Harness::new(vec![text_script("Hello from the runtime")], None).await;

    let (status, _) = harness.prompt("hi").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = harness.wait().await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    assert_eq!(assistants.len(), 1);
    assert!(
        assistants[0]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );

    let events = harness.log().await;
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "session.execution.succeeded")
    );
    assert_eq!(harness.model.calls(), 1);

    let (status, body) = call(&harness.app, Method::GET, "/api/session/active", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap(), json!({ "data": {} }));

    harness.runtime.expect("runtime").shutdown().await;
}

#[tokio::test]
async fn tool_turn_reads_a_real_file() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_1",
                "read",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("the file says hello"),
        ],
        None,
    )
    .await;

    let (status, _) = harness.prompt("read the file").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = harness.wait().await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    let tool_parts: Vec<&Value> = assistants.iter().flat_map(|m| tool_states(m)).collect();
    assert_eq!(tool_parts.len(), 1);
    assert_eq!(tool_parts[0]["status"], "completed");
    assert_eq!(tool_parts[0]["input"]["path"], "hello.txt");

    let events = harness.log().await;
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "session.tool.success")
    );
    assert_eq!(harness.model.calls(), 2);

    harness.runtime.expect("runtime").shutdown().await;
}

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::support::{
    Harness, assistants, expectation, text_script, tool_script, tool_states, wait_for_permission,
};

#[tokio::test]
async fn permission_ask_waits_for_once_reply() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_shell",
                "shell",
                json!({"command": "echo ok", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Some(json!([{"action": "shell", "resource": "*", "effect": "ask"}])),
    )
    .await;

    let (status, _) = harness.prompt("run it").await;
    assert_eq!(status, StatusCode::OK);

    let request = wait_for_permission(&harness).await;
    assert_eq!(request["action"], "shell");
    assert_eq!(request["sessionID"], harness.session);
    assert_eq!(request["source"]["type"], "tool");
    assert!(request["id"].as_str().unwrap().starts_with("per_"));

    let id = request["id"].as_str().unwrap().to_owned();
    assert_eq!(harness.reply(&id, "once").await, StatusCode::NO_CONTENT);
    let (status, body) = harness.wait().await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let messages = harness.messages().await;
    let tool_parts: Vec<&Value> = assistants(&messages)
        .iter()
        .flat_map(|message| tool_states(message))
        .collect();
    assert_eq!(tool_parts.len(), 1);
    assert_eq!(tool_parts[0]["status"], "completed");

    let events = harness.log().await;
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "session.execution.succeeded")
    );
    assert!(harness.pending().await.is_empty());

    harness.runtime.expect("runtime").shutdown().await;
}

#[tokio::test]
async fn permission_reject_fails_the_tool() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_shell",
                "shell",
                json!({"command": "echo ok", "expectation": expectation()}),
            ),
            text_script("the tool was rejected"),
        ],
        Some(json!([{"action": "shell", "resource": "*", "effect": "ask"}])),
    )
    .await;

    let (status, _) = harness.prompt("run it").await;
    assert_eq!(status, StatusCode::OK);
    let request = wait_for_permission(&harness).await;
    let id = request["id"].as_str().unwrap().to_owned();
    assert_eq!(harness.reply(&id, "reject").await, StatusCode::NO_CONTENT);
    let (status, body) = harness.wait().await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let messages = harness.messages().await;
    let tool_parts: Vec<&Value> = assistants(&messages)
        .iter()
        .flat_map(|message| tool_states(message))
        .collect();
    assert_eq!(tool_parts.len(), 1);
    assert_eq!(tool_parts[0]["status"], "error");
    let message = tool_parts[0]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.starts_with("not now"), "{message}");
    assert!(
        message.contains("[reason_code=user_denied; Ask the user to allow"),
        "http scenario carries structured reason code + remediation: {message}"
    );

    let events = harness.log().await;
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "session.tool.failed")
    );

    harness.runtime.expect("runtime").shutdown().await;
}

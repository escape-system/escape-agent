use std::sync::Arc;

use crate::common::{TIMEOUT, spawn};
use escape_antigravity::acp::AcpError;
use escape_antigravity::acp::client::{AutoApproveClient, DenyAllClient};
use escape_antigravity::acp::protocol::{ContentBlock, SessionUpdate, ToolCallStatus};
use escape_antigravity::acp::session::AcpClient;

#[tokio::test]
async fn initialize_reports_honest_identity_and_capabilities() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    assert!(client.capabilities().can_load_session());
    assert!(client.capabilities().can_logout());
    let methods: Vec<&str> = client
        .auth_methods()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        methods,
        ["oauth-personal", "gemini-api-key", "terminal-login"]
    );
    let terminal = client
        .auth_methods()
        .iter()
        .find(|m| m.id == "terminal-login")
        .expect("terminal method");
    assert!(!terminal.is_agent_flow());
    client.shutdown().await;
}

#[tokio::test]
async fn prompt_streams_updates_and_deny_all_rejects_permission() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    let mut updates = client.subscribe();
    let session = client
        .new_session(&std::env::current_dir().expect("cwd"), Vec::new(), TIMEOUT)
        .await
        .expect("session");
    assert_eq!(session.session_id, "sess_fake_1");

    let response = client
        .prompt(
            &session.session_id,
            vec![ContentBlock::text("run the tests")],
            TIMEOUT,
        )
        .await
        .expect("prompt");
    assert!(response.is_end_turn());

    // The fake streams "hel" + "lo"; DenyAllClient answers the permission
    // request with `cancelled` because no reject option is reached first.
    let mut text = String::new();
    while let Ok(event) = updates.try_recv() {
        if let SessionUpdate::AgentMessageChunk(chunk) = event.update
            && let ContentBlock::Text { text: part, .. } = chunk.content
        {
            text.push_str(&part);
        }
    }
    assert_eq!(text, "hello");
    client.shutdown().await;
}

#[tokio::test]
async fn cancel_is_a_notification_and_errors_are_typed() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    client.cancel("sess_fake_1").await.expect("cancel");
    // `session/close` is not advertised by the fake: refuse instead of sending.
    let error = client
        .close_session("sess_fake_1", TIMEOUT)
        .await
        .expect_err("unsupported");
    assert!(matches!(error, AcpError::Unsupported("session/close")));
    // An unknown request method maps the agent's JSON-RPC error.
    let error = client
        .connection()
        .request("no/such/method", None, TIMEOUT)
        .await
        .expect_err("method not found");
    assert!(matches!(error, AcpError::Agent { code: -32601, .. }));
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_replays_history() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    let mut updates = client.subscribe();
    client
        .load_session(
            "sess_existing",
            &std::env::current_dir().expect("cwd"),
            Vec::new(),
            TIMEOUT,
        )
        .await
        .expect("load");
    let event = updates.try_recv().expect("replayed update");
    assert_eq!(event.session_id, "sess_existing");
    assert!(matches!(event.update, SessionUpdate::UserMessageChunk(_)));
    client.shutdown().await;
}

#[tokio::test]
async fn auto_approve_selects_the_allow_option() {
    let process = spawn();
    let cwd = std::env::current_dir().expect("cwd");
    let handler = AutoApproveClient::new(vec![cwd.clone()]);
    let client = AcpClient::connect(process, Arc::new(handler), TIMEOUT)
        .await
        .expect("connect");
    let session = client
        .new_session(&cwd, Vec::new(), TIMEOUT)
        .await
        .expect("session");
    let response = client
        .prompt(&session.session_id, vec![ContentBlock::text("go")], TIMEOUT)
        .await
        .expect("prompt");
    assert_eq!(response.stop_reason, "end_turn");
    client.shutdown().await;
}

#[tokio::test]
async fn tool_call_updates_decode_status() {
    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_1",
        "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]
    }))
    .expect("update");
    match update {
        SessionUpdate::ToolCallUpdate(update) => {
            assert_eq!(update.tool_call_id, "call_1");
            assert_eq!(update.status, Some(ToolCallStatus::Completed));
        }
        other => panic!("unexpected {other:?}"),
    }
}

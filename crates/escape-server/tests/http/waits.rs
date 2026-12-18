//! HTTP wire contract for `/waits` and idle/timeout background behavior.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::waits_support::{WaitHarness, call, text_events, tool_events};

#[tokio::test]
async fn idle_session_waits_and_background_contract() {
    let harness = WaitHarness::new(Vec::new()).await;
    let sid = harness.session.clone();

    let waits = harness.waits(&sid).await;
    assert!(
        waits.is_empty(),
        "idle session has no active waits: {waits:?}"
    );

    let (status, body) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/background"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none());
    let (status, body) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/background"),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "repeated detach is idempotent"
    );
    assert!(body.is_none());

    let child = harness.create_child("ses_waits_child_idle").await;
    assert!(harness.waits(&child).await.is_empty());
    assert_eq!(harness.background(&child).await, StatusCode::NO_CONTENT);

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/session/ses_missing_waits/waits",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "SessionNotFoundError");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/session/ses_missing_waits/background",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "SessionNotFoundError");
}

#[tokio::test]
async fn timeout_settles_wait_and_later_detach_is_a_noop() {
    let harness = WaitHarness::new(vec![
        tool_events(&[(
            "call_timeout",
            "shell",
            json!({"command": "echo slow", "lane": "waits-timeout", "timeout": 1}),
        )]),
        text_events("parent after timeout"),
    ])
    .await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "start").await;

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let waits = harness.waits(&sid).await;
        if waits.is_empty() && harness.model.calls() >= 2 {
            break;
        }
        assert!(
            deadline > std::time::Instant::now(),
            "timeout wait never settled: {waits:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(harness.background(&sid).await, StatusCode::NO_CONTENT);
    assert!(harness.waits(&sid).await.is_empty());
    let messages = harness.messages(&sid).await;
    let error_part = messages
        .iter()
        .filter_map(|message| {
            message
                .get("content")
                .and_then(serde_json::Value::as_array)
                .cloned()
        })
        .flatten()
        .find(|part| {
            part.get("type").and_then(serde_json::Value::as_str) == Some("tool")
                && part
                    .pointer("/state/status")
                    .and_then(serde_json::Value::as_str)
                    == Some("error")
        })
        .expect("timed-out shell tool part");
    assert_eq!(
        error_part
            .pointer("/state/metadata/status")
            .and_then(serde_json::Value::as_str),
        Some("timeout")
    );
}

//! Foreground shell detach through the real router, runtime, Wait Manager and
//! job service: prompt return, durable tool part, notification, wait settle.

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::waits_support::{WaitHarness, call, text_events, tool_events};

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn foreground_shell_detach_returns_promptly_and_completes_in_background() {
    let harness = WaitHarness::new(vec![
        tool_events(&[(
            "call_shell",
            "shell",
            json!({"command": "echo detached-build", "lane": "waits-shell", "timeout": 60_000}),
        )]),
        text_events("parent continued"),
    ])
    .await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "start").await;
    let waits = harness.wait_for_waits(&sid, 1).await;
    let wait = &waits[0];
    assert_eq!(wait["sessionID"], sid);
    assert_eq!(wait["toolCallID"], "call_shell");
    assert_eq!(wait["kind"], "shell");
    assert_eq!(wait["canBackground"], true);
    assert_eq!(wait["status"], "foreground");
    assert!(wait.get("detached").is_none());
    assert!(wait.get("settled").is_none());
    assert!(wait["created"].as_i64().is_some());
    let wait_id = wait["id"].as_str().expect("wait id").to_owned();
    let job_id = wait["targetID"].as_str().expect("job id").to_owned();
    assert!(job_id.starts_with("job_"));

    let parts = harness.wait_for_running_tool_parts(1).await;
    let running_meta = parts[0].pointer("/state/metadata").expect("running meta");
    assert_eq!(running_meta["waitID"], wait_id);
    assert_eq!(running_meta["status"], "running");
    assert_eq!(running_meta["job"], job_id);
    assert_eq!(running_meta["lane"], "waits-shell");
    assert_eq!(running_meta["subscribed"], true);

    let started = Instant::now();
    let (status, body) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/background"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none());
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(harness.background(&sid).await, StatusCode::NO_CONTENT);

    let detached = harness.waits(&sid).await;
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0]["id"], wait_id);
    assert_eq!(detached[0]["status"], "detached");
    assert_eq!(detached[0]["canBackground"], true);
    assert!(detached[0]["detached"].as_i64().is_some());
    assert!(detached[0].get("settled").is_none());

    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.model.calls() < 2 {
        assert!(deadline > Instant::now(), "detached shell blocked the turn");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let messages = harness.messages(&sid).await;
    let tool_part = messages
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
        .flatten()
        .find(|part| {
            part.pointer("/state/metadata/waitID")
                .and_then(Value::as_str)
                == Some(wait_id.as_str())
        })
        .expect("durable completed tool part");
    assert_eq!(
        tool_part.pointer("/state/status").and_then(Value::as_str),
        Some("completed")
    );
    let completed = tool_part
        .pointer("/state/metadata")
        .expect("completed meta");
    assert_eq!(completed["waitID"], wait_id);
    assert_eq!(completed["status"], "running");
    assert_eq!(completed["background"], true);
    assert_eq!(completed["notify"], true);
    assert_eq!(completed["subscribed"], true);
    assert_eq!(completed["job"], job_id);

    let job = harness.jobs.job(&job_id).await.expect("job exists");
    assert!(job.notify_on_finish, "detach keeps completion notification");
    assert_eq!(job.notify_session_id.as_deref(), Some(sid.as_str()));
    harness.runner.release();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waits = harness.waits(&sid).await;
        let inbox = harness.store.list_inbox(&sid).await.expect("inbox");
        let notified = inbox.iter().any(|item| {
            item.pointer("/payload/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<job-completed"))
        }) || harness.messages(&sid).await.iter().any(|message| {
            message
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<job-completed"))
        });
        if waits.is_empty() && notified {
            break;
        }
        assert!(
            deadline > Instant::now(),
            "wait did not settle or notification missing: waits={waits:?} inbox={inbox:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    harness.jobs.shutdown().await;
}

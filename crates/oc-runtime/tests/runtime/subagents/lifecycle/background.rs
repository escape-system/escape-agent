//! Background subagent watcher delivery, deleted-child failure, and timeouts.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::session_messages;
use crate::support::*;

#[tokio::test]
async fn subagent_background_returns_running_and_the_watcher_reports() {
    let harness = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let tool = subagent_tool(&harness, "subagent");
    let result = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "background child",
                "prompt": "work",
                "background": true,
            }),
        )
        .await
        .expect("background spawn");
    let output = result.output.expect("output");
    let status: Value = serde_json::from_str(&output).expect("json output");
    assert_eq!(status["status"], "running");
    let child = status["sessionID"].as_str().expect("child id").to_owned();

    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let messages = session_messages(&harness.store, &harness.session).await;
        if let Some(message) = messages.iter().find(|message| {
            message["type"] == "synthetic"
                && message["metadata"]["source"] == "subagent"
                && message["metadata"]["childID"] == child.as_str()
        }) {
            assert!(
                message["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("child final")
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "watcher never reported the child"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        session_messages(&harness.store, &child)
            .await
            .iter()
            .filter(|message| message["type"] == "assistant")
            .count(),
        1
    );

    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("parent settles after the synthetic message");
    let delivered: Vec<Value> = session_messages(&harness.store, &harness.session)
        .await
        .into_iter()
        .filter(|message| {
            message["type"] == "synthetic"
                && message["metadata"]["source"] == "subagent"
                && message["metadata"]["childID"] == child.as_str()
        })
        .collect();
    assert_eq!(delivered.len(), 1, "completion is delivered exactly once");
    assert_eq!(delivered[0]["metadata"]["state"], "completed");
    assert!(
        delivered[0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("state=\"completed\"")
    );
}

#[tokio::test]
async fn subagent_reports_a_deleted_child_as_failed() {
    let harness = Harness::new(
        vec![Script::HangAfter(Vec::new())],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false, "timeout_seconds": 60}}),
        None,
    )
    .await;
    let tool = subagent_tool(&harness, "subagent");
    let context = tool_context(&harness, &harness.session);
    let handle = tokio::spawn(async move {
        tool.execute(
            &context,
            json!({
                "agent": "general",
                "description": "doomed child",
                "prompt": "work",
                "background": false,
            }),
        )
        .await
    });

    let child = tokio::time::timeout(EVENT_WAIT, async {
        loop {
            for id in child_sessions(&harness.store, &harness.session).await {
                if !session_messages(&harness.store, &id).await.is_empty() {
                    return id;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("child prompt was promoted");
    harness
        .store
        .delete_session(&child)
        .await
        .expect("child deleted");

    // A deleted child is a FAILURE for the parent: an `Ok(ToolResult)` here
    // would be published as `session.tool.success` even though no result exists.
    let error = tokio::time::timeout(EVENT_WAIT, handle)
        .await
        .expect("wait_child notices the deleted session")
        .expect("tool task")
        .expect_err("a deleted child must not report success");
    assert!(
        error.message.contains("state=\"failed\""),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("session deleted"),
        "{}",
        error.message
    );
    let metadata = error.metadata.as_ref().expect("failure metadata");
    assert_eq!(metadata["sessionID"], child.as_str());
    assert_eq!(metadata["status"], "failed");
}

#[tokio::test]
async fn subagent_background_watcher_reports_a_timeout() {
    let harness = Harness::new(
        vec![delayed_text_script("late child", Duration::from_secs(10))],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true, "timeout_seconds": 1}}),
        None,
    )
    .await;
    let tool = subagent_tool(&harness, "subagent");
    let result = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "slow child",
                "prompt": "work",
            }),
        )
        .await
        .expect("background spawn");
    let status: Value =
        serde_json::from_str(result.output.as_deref().expect("output")).expect("json output");
    assert_eq!(status["status"], "running");
    let child = status["sessionID"].as_str().expect("child id").to_owned();

    let message = tokio::time::timeout(EVENT_WAIT, async {
        loop {
            if let Some(message) = session_messages(&harness.store, &harness.session)
                .await
                .into_iter()
                .find(|message| {
                    message["type"] == "synthetic"
                        && message["metadata"]["source"] == "subagent"
                        && message["metadata"]["childID"] == child.as_str()
                })
            {
                return message;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("bounded watcher reported the timeout");
    let text = message["text"].as_str().unwrap_or_default();
    assert!(text.contains("state=\"failed\""), "{text}");
    assert!(text.contains("reason=\"timeout after 1s\""), "{text}");
    assert_eq!(message["metadata"]["state"], "failed");
    assert_eq!(message["metadata"]["reason"], "timeout after 1s");

    // The timeout cancels the child instead of leaving a zombie behind.
    harness
        .runtime
        .wait_idle(&child, IDLE_WAIT)
        .await
        .expect("timed-out child settles");
    assert!(
        !harness.runtime.active().contains(&child),
        "timed-out child is still active"
    );
    let child_messages = session_messages(&harness.store, &child).await;
    let idle = child_messages
        .iter()
        .find(|message| message["type"] == "idle")
        .expect("child idle row");
    assert_eq!(idle["outcome"], "interrupted");

    // Exactly one synthetic describes this timeout.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let delivered = session_messages(&harness.store, &harness.session)
        .await
        .into_iter()
        .filter(|message| {
            message["type"] == "synthetic"
                && message["metadata"]["source"] == "subagent"
                && message["metadata"]["childID"] == child.as_str()
        })
        .count();
    assert_eq!(delivered, 1, "timeout must be delivered exactly once");
}

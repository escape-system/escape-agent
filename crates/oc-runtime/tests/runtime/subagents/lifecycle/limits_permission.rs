//! Permission cleanup on timeout and pre-creation spawn limits.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::super::session_messages;
use crate::support::*;

#[tokio::test]
async fn subagent_timeout_drops_a_pending_permission_ask() {
    let handler = Arc::new(PendingReadAsk::default());
    let harness = Harness::new(
        vec![tool_script(
            "call_pending_read",
            json!({"path": "hello.txt", "expectation": expectation()}),
        )],
        handler.clone(),
        json!({
            "permission": {"read": {"*": "ask"}},
            "subagents": {"background_default": false, "timeout_seconds": 1},
        }),
        None,
    )
    .await;
    let tool = subagent_tool(&harness, "subagent");
    let started = Instant::now();
    let result = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "asks for permission",
                "prompt": "read the file",
            }),
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "foreground wait must bound to one timeout: {:?}",
        started.elapsed()
    );
    let error = result.expect_err("a timed-out subagent must not report success");
    assert!(
        error.message.contains("timed out after 1s"),
        "{}",
        error.message
    );
    let metadata = error.metadata.as_ref().expect("timeout metadata");
    assert_eq!(metadata["status"], "failed");
    let child = metadata["sessionID"]
        .as_str()
        .expect("the error names the timed-out child")
        .to_owned();

    let message = tokio::time::timeout(Duration::from_millis(2_500), async {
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
    .expect("timeout reported");
    let text = message["text"].as_str().unwrap_or_default();
    assert!(text.contains("reason=\"timeout after 1s\""), "{text}");

    harness
        .runtime
        .wait_idle(&child, IDLE_WAIT)
        .await
        .expect("timed-out child settles");
    assert!(
        !harness.runtime.active().contains(&child),
        "timed-out child is still active"
    );
    // The permission guard was dropped when the child was cancelled.
    assert_eq!(handler.pending(), 0, "the permission ask is still pending");
    assert_eq!(handler.dropped(), 1, "the ask was raised and dropped once");
    let child_messages = session_messages(&harness.store, &child).await;
    let idle = child_messages
        .iter()
        .find(|message| message["type"] == "idle")
        .expect("child idle row");
    assert_eq!(idle["outcome"], "interrupted");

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

#[tokio::test]
async fn subagent_rejects_depth_and_child_limits_before_creation() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {
            "max_depth": 5,
            "max_children_per_session": 0,
            "background_default": false,
        }}),
        None,
    )
    .await;
    let tool = subagent_tool(&harness, "subagent");
    let ctx = tool_context(&harness, &harness.session);

    let depth = tool
        .execute(
            &ctx,
            json!({
                "agent": "general",
                "description": "too deep",
                "prompt": "work",
                "spawn": {"max_depth": 0},
            }),
        )
        .await
        .expect_err("depth limit");
    assert!(depth.message.contains("depth"), "{}", depth.message);
    let children = tool
        .execute(
            &ctx,
            json!({"agent": "general", "description": "too many", "prompt": "work"}),
        )
        .await
        .expect_err("child limit");
    assert!(
        children.message.contains("children"),
        "{}",
        children.message
    );
    assert!(
        child_sessions(&harness.store, &harness.session)
            .await
            .is_empty()
    );
}

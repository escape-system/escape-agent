//! Idle repair on restart: crashed parent and foreground child sessions return
//! to idle and the child is repaired before the parent.

use std::sync::Arc;
use std::time::Duration;

use escape_store::{NewEvent, NewMessage};
use serde_json::json;

use super::helpers::terminals;
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn crash_recovery_marks_crashed_sessions_idle_and_repairs_child_before_parent() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let child = "ses_fg_crashed_child";
    create_child(&harness, &harness.session, child, "general").await;
    let now = escape_types::now_millis();

    // Parent had a prior settled turn (`succeeded`), then started a new turn,
    // called a foreground subagent, and crashed before either finished.
    harness
        .store
        .append_event(NewEvent {
            id: "evt_parent_turn1_done".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: "session.execution.succeeded".to_owned(),
            data: json!({ "sessionID": harness.session }),
            durable: true,
            version: 1,
            created: now,
        })
        .await
        .expect("prior terminal");
    harness
        .store
        .append_event(NewEvent {
            id: "evt_parent_turn2_start".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: "session.execution.started".to_owned(),
            data: json!({ "sessionID": harness.session }),
            durable: true,
            version: 1,
            created: now + 1,
        })
        .await
        .expect("turn 2 started");
    harness
        .store
        .mark_session_busy(&harness.session, now + 10)
        .await
        .expect("parent busy");
    harness
        .store
        .mark_session_busy(child, now + 5)
        .await
        .expect("child busy");
    // Bump parent `time_updated` after child so DESC order visits parent first
    // unless recovery orders children before parents.
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                title: Some("parent newer".to_owned()),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("touch parent");

    harness
        .store
        .append_message(NewMessage {
            id: "msg_parent_fg".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now + 10},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{
                    "type": "tool",
                    "id": "call_fg",
                    "name": "subagent",
                    "state": {
                        "status": "running",
                        "input": {
                            "description": "fg child",
                            "agent": "general",
                            "prompt": "do work",
                            "background": false
                        },
                        "metadata": {"sessionID": child, "status": "running"}
                    },
                    "time": {"created": now + 10}
                }]
            }),
            time_created: now + 10,
        })
        .await
        .expect("parent msg");
    harness
        .store
        .append_message(NewMessage {
            id: "msg_child_fg".to_owned(),
            session_id: child.to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now + 5},
                "agent": "general",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{"type": "text", "text": "partial child work"}]
            }),
            time_created: now + 5,
        })
        .await
        .expect("child msg");

    let runtime = harness.restart();
    runtime.start().await.expect("start after crash");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Both child and parent must now be idle (`interrupted`), never stuck `busy`.
    let child_row = harness
        .store
        .get_session(child)
        .await
        .expect("read child")
        .expect("child exists");
    assert_eq!(child_row["outcome"], "interrupted");
    assert!(child_row["time"]["idle"].is_i64());
    let child_node = harness
        .store
        .session_node(child)
        .await
        .expect("child node")
        .expect("node exists");
    assert_eq!(child_node.status, "interrupted");
    assert_eq!(child_node.idle_reason.as_deref(), Some("shutdown"));
    assert_eq!(
        harness
            .store
            .active_child_count(&harness.session)
            .await
            .expect("active children"),
        0
    );

    let parent_row = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("read parent")
        .expect("parent exists");
    assert_eq!(parent_row["outcome"], "interrupted");
    assert!(parent_row["time"]["idle"].is_i64());

    // Parent's second turn must receive its own `session.execution.interrupted`
    // terminal after `session.execution.started`.
    assert_eq!(
        terminals(&harness.store, &harness.session).await,
        vec![
            "session.execution.succeeded".to_owned(),
            "session.execution.interrupted".to_owned(),
        ]
    );

    // Parent's foreground `subagent` tool part sees the child's cancelled outcome
    // and no duplicate synthetic failure is injected into parent's inbox.
    let parent_msg = harness
        .store
        .get_message(&harness.session, "msg_parent_fg")
        .await
        .expect("read parent msg")
        .expect("parent msg exists");
    let tool_err = parent_msg["content"][0]["state"]["error"]["message"]
        .as_str()
        .expect("repaired tool error message");
    assert!(
        tool_err.contains(&format!("sessionID=\"{child}\" state=\"cancelled\"")),
        "{tool_err}"
    );
    assert!(
        harness.inbox().await.is_empty(),
        "foreground child must not double-deliver"
    );
    assert_eq!(
        harness
            .messages()
            .await
            .iter()
            .filter(|message| message["type"] == "synthetic")
            .count(),
        0
    );
}

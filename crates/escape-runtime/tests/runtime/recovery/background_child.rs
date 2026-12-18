//! Background child crash recovery: interrupted children settle exactly once,
//! and settled detached children deliver completed output on recovery.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_store::{NewEvent, NewMessage, NewSession, NewSessionTree};
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn crash_recovery_settles_an_interrupted_background_child_once() {
    let harness = Harness::new(
        vec![text_script("recovered")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let child = "ses_recovered_child";
    let now = escape_types::now_millis();
    let parent_info = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("parent")
        .expect("parent exists");
    let directory = parent_info["location"]["directory"]
        .as_str()
        .expect("directory")
        .to_owned();
    let project = parent_info["projectID"]
        .as_str()
        .expect("project")
        .to_owned();
    harness
        .store
        .create_session_with_tree(
            NewSession {
                id: child.to_owned(),
                parent_id: Some(harness.session.clone()),
                project_id: project,
                directory,
                title: Some("background child".to_owned()),
                agent: Some("general".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: now,
            },
            NewSessionTree {
                root_id: harness.session.clone(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: false,
            },
        )
        .await
        .expect("child session");

    // The parent finished its background spawn: the tool part is complete and
    // carries `status:"running"`, which is what a crashed watcher leaves behind.
    harness
        .store
        .append_message(NewMessage {
            id: "msg_parent_bg".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now, "streamed": now, "completed": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "finish": "stop",
                "content": [{
                    "type": "tool",
                    "id": "call_bg",
                    "name": "subagent",
                    "executed": true,
                    "state": {
                        "status": "completed",
                        "input": {
                            "description": "background child",
                            "agent": "general",
                            "prompt": "do the work",
                            "background": true
                        },
                        "content": [{
                            "type": "text",
                            "text": format!("{{\"sessionID\":\"{child}\",\"status\":\"running\"}}")
                        }],
                        "metadata": {"sessionID": child, "status": "running"}
                    },
                    "time": {"created": now, "ran": now, "completed": now}
                }]
            }),
            time_created: now,
        })
        .await
        .expect("parent message");
    // The child died mid-tool.
    harness
        .store
        .append_message(NewMessage {
            id: "msg_child_stale".to_owned(),
            session_id: child.to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now},
                "agent": "general",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{
                    "type": "tool",
                    "id": "call_child",
                    "name": "shell",
                    "state": {"status": "running", "input": {"command": "sleep 30"}},
                    "time": {"created": now}
                }]
            }),
            time_created: now,
        })
        .await
        .expect("child message");

    let runtime = harness.restart();
    runtime.start().await.expect("start after crash");
    let deadline = Instant::now() + EVENT_WAIT;
    let synthetics = loop {
        let messages = harness.messages().await;
        let synthetics: Vec<Value> = messages
            .iter()
            .filter(|message| message["type"] == "synthetic")
            .cloned()
            .collect();
        if !synthetics.is_empty() || Instant::now() > deadline {
            break synthetics;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(synthetics.len(), 1, "{synthetics:?}");
    let synthetic = &synthetics[0];
    assert_eq!(synthetic["metadata"]["childID"], child);
    assert_eq!(synthetic["metadata"]["state"], "failed");
    assert!(
        synthetic["text"]
            .as_str()
            .expect("synthetic text")
            .contains(&format!("sessionID=\"{child}\" state=\"failed\""))
    );
    let child_message = harness
        .store
        .get_message(child, "msg_child_stale")
        .await
        .expect("child message")
        .expect("child row");
    assert_eq!(child_message["finish"], "error");
    assert_eq!(child_message["content"][0]["state"]["status"], "error");

    // A second boot must not duplicate the settlement.
    let runtime = harness.restart();
    runtime.start().await.expect("second start");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let synthetics = harness
        .messages()
        .await
        .iter()
        .filter(|message| message["type"] == "synthetic")
        .count();
    assert_eq!(synthetics, 1);
}

#[tokio::test]
async fn settled_succeeded_detached_child_delivers_completed_on_recovery() {
    let harness = Harness::new(
        vec![text_script("parent acknowledged")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let now = escape_types::now_millis();
    let child_id = "ses_settled_child_recovery";

    create_child(&harness, &harness.session, child_id, "general").await;

    // Parent has a detached subagent tool call marked completed + metadata status=running.
    harness
        .store
        .append_message(NewMessage {
            id: "msg_parent_spawn".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": { "created": now, "completed": now + 10 },
                "agent": "engineer",
                "model": { "providerID": "test", "id": "alpha" },
                "finish": "tool-calls",
                "content": [{
                    "type": "tool",
                    "id": "call_sub_1",
                    "name": "subagent",
                    "executed": true,
                    "state": {
                        "status": "completed",
                        "input": { "agent": "general", "description": "work", "background": true },
                        "content": [{"type": "text", "text": "spawned"}],
                        "metadata": { "sessionID": child_id, "status": "running" }
                    },
                    "time": { "created": now, "completed": now + 5 }
                }]
            }),
            time_created: now,
        })
        .await
        .expect("parent msg");

    // Child completed cleanly with final assistant output and succeeded terminal before restart.
    harness
        .store
        .append_event(NewEvent {
            id: "evt_child_ok".to_owned(),
            aggregate_id: child_id.to_owned(),
            kind: "session.execution.succeeded".to_owned(),
            data: json!({ "sessionID": child_id }),
            durable: true,
            version: 1,
            created: now + 20,
        })
        .await
        .expect("child terminal");
    harness
        .store
        .mark_session_busy(child_id, now + 1)
        .await
        .expect("busy before idle repair");
    harness
        .store
        .append_message(NewMessage {
            id: "msg_child_done".to_owned(),
            session_id: child_id.to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": { "created": now + 15, "completed": now + 20 },
                "agent": "general",
                "model": { "providerID": "test", "id": "alpha" },
                "finish": "stop",
                "content": [{"type": "text", "text": "verified child output"}]
            }),
            time_created: now + 15,
        })
        .await
        .expect("child assistant");

    let runtime = harness.restart();
    runtime.start().await.expect("start recovery");

    let deadline = Instant::now() + EVENT_WAIT;
    let synthetic = loop {
        let messages = harness.messages().await;
        if let Some(found) = messages.into_iter().find(|m| m["type"] == "synthetic") {
            break found;
        }
        assert!(
            Instant::now() <= deadline,
            "recovered child delivery never arrived in parent transcript"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let text = synthetic["text"].as_str().unwrap_or("");
    assert!(
        text.contains(&format!("sessionID=\"{child_id}\" state=\"completed\""))
            && text.contains("verified child output"),
        "settled child must deliver completed output, not failed: {text}"
    );
}

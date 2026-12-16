//! Peer organizer placement, tools, and boot recovery in `/complex` mode.

use std::sync::Arc;

use oc_runtime::SubagentTools;
use serde_json::{Value, json};

use super::super::session_messages;
use crate::support::*;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn organizer_peer_keeps_tools_and_coordinator_prompt_in_complex_mode_and_recovers() {
    let harness = Harness::new(
        vec![text_script("organizer ok"), text_script("nested ok")],
        Arc::new(AllowAll),
        json!({
            "subagents": { "background_default": true }
        }),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                metadata: Some(json!({"subagentMode": "complex"})),
                ..oc_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch complex mode");

    let registry = SubagentTools::new(harness.runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");

    // Default peer placement keeps depth=0 + peerID=root, keeps `read`, and
    // receives coordinator placement instructions rather than root primary ones.
    let org_res = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "complex broker",
                "prompt": "inspect setup",
                "background": true,
            }),
        )
        .await
        .expect("spawn peer organizer in complex mode");
    let org_id = org_res.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    harness
        .runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle");
    let reqs = harness.model.requests();
    let captured_request = reqs
        .iter()
        .find(|r| {
            r.messages.iter().any(|m| {
                m.content
                    .iter()
                    .filter_map(oc_llm::ContentPart::as_text)
                    .any(|t| t.contains("inspect setup"))
            })
        })
        .expect("organizer request recorded");
    let system_text = captured_request.system.join("\n");
    assert!(
        !system_text.contains("You are the Root Primary Orchestrator"),
        "peer organizer must not be given root primary orchestrator prompt: {system_text}"
    );
    assert!(
        system_text.contains("[Coordinator Placement]")
            && system_text.contains(&format!("peerID: \"{}\"", harness.session)),
        "peer organizer prompt should describe peer placement: {system_text}"
    );
    assert!(
        captured_request.tools.iter().any(|t| t.name == "read"),
        "peer organizer retains read in /complex mode"
    );

    // Explicit `spawn.attach: "child"` preserves nested child placement when asked.
    let nested_res = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "nested coordinator",
                "prompt": "stay nested",
                "background": true,
                "spawn": { "attach": "child" },
            }),
        )
        .await
        .expect("explicit child attach still works");
    let nested_id = nested_res.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("nested id")
        .to_owned();
    harness
        .runtime
        .wait_idle(&nested_id, IDLE_WAIT)
        .await
        .expect("nested idle");
    let nested_node = harness
        .store
        .session_node(&nested_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(
        nested_node.parent_id.as_deref(),
        Some(harness.session.as_str())
    );
    assert_eq!(nested_node.peer_id, None);
    assert_eq!(nested_node.depth, 1);

    // Boot recovery: simulate a crashed busy peer organizer launched via root's `subagent` tool.
    let now = oc_types::now_millis();
    harness
        .store
        .append_message(oc_store::NewMessage {
            id: "msg_root_spawn_org".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{
                    "type": "tool",
                    "id": "call_org_bg",
                    "name": "subagent",
                    "state": {
                        "status": "completed",
                        "input": {
                            "agent": "organizer",
                            "description": "complex broker",
                            "prompt": "inspect setup",
                            "background": true
                        },
                        "metadata": {"sessionID": org_id, "status": "running"}
                    },
                    "time": {"created": now, "completed": now + 1}
                }]
            }),
            time_created: now,
        })
        .await
        .expect("root tool msg");
    harness
        .store
        .append_event(oc_store::NewEvent {
            id: "evt_org_crash_start".to_owned(),
            aggregate_id: org_id.clone(),
            kind: "session.execution.started".to_owned(),
            data: json!({ "sessionID": org_id }),
            durable: true,
            version: 1,
            created: now + 5,
        })
        .await
        .expect("org crash start");
    harness
        .store
        .mark_session_busy(&org_id, now + 10)
        .await
        .expect("mark org busy");

    let restarted = harness.restart();
    restarted.start().await.expect("boot recovery");
    restarted
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after recovery");
    let root_msgs = session_messages(&harness.store, &harness.session).await;
    let root_inbox = harness
        .store
        .list_inbox(&harness.session)
        .await
        .expect("root inbox");
    assert!(
        root_msgs.iter().any(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(&org_id)
        }) || root_inbox.iter().any(|item| {
            item.pointer("/payload/metadata/childID")
                .and_then(Value::as_str)
                == Some(&org_id)
        }),
        "boot recovery settled crashed peer organizer back to main session via peerID: msgs={root_msgs:?} inbox={root_inbox:?}"
    );
}

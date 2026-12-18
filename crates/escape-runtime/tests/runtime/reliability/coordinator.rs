//! Coordinator single completion delivery: `talk(kind="answer")` suppresses the
//! duplicate `<subagent state="completed">` fallback wake.

use std::sync::Arc;
use std::time::Duration;

use escape_runtime::SubagentTools;
use serde_json::{Value, json};

use super::helpers::tool_ctx;
use crate::support::*;

#[tokio::test]
async fn coordinator_talk_answer_prevents_duplicate_subagent_completed_wake() {
    let harness = Harness::new(
        vec![
            // Organizer step 1: send answer via `talk` back to peer/parent (`to` omitted -> resolves peer/root).
            named_tool_script(
                "talk",
                "call_org_answer",
                json!({
                    "kind": "answer",
                    "text": "final synthesis ready",
                    "expectation": expectation()
                }),
            ),
            // Organizer step 2: finish cleanly after talk.
            text_script("final synthesis ready"),
            // Root turn reacting to the single wakeup.
            text_script("acknowledged once"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": { "complex": { "enabled": true, "level": 4 } }
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch L4 for organizer");

    let tools = SubagentTools::new(harness.runtime.clone()).registry();
    let spawn = tools.get("subagent").expect("subagent tool").clone();

    let spawn_out = spawn
        .execute(
            &tool_ctx(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coordinate task",
                "prompt": "do work and answer once",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = spawn_out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    // Wait for coordinator and root wake to settle.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let msgs = harness.messages().await;
        let peer_answers = msgs
            .iter()
            .filter(|m| {
                m.pointer("/metadata/source").and_then(Value::as_str) == Some("peer")
                    && m.pointer("/metadata/from").and_then(Value::as_str) == Some(org_id.as_str())
            })
            .count();
        let active = harness.runtime.active();
        if peer_answers >= 1 && !active.iter().any(|s| s == &harness.session || s == &org_id) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for single delivery: msgs={msgs:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Small settle grace to confirm no delayed fallback <subagent state="completed"> arrives.
    tokio::time::sleep(Duration::from_millis(120)).await;
    let msgs = harness.messages().await;
    let peer_count = msgs
        .iter()
        .filter(|m| {
            m.pointer("/metadata/source").and_then(Value::as_str) == Some("peer")
                && m.pointer("/metadata/from").and_then(Value::as_str) == Some(org_id.as_str())
        })
        .count();
    let fallback_subagent_count = msgs
        .iter()
        .filter(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(org_id.as_str())
        })
        .count();

    assert_eq!(peer_count, 1, "peer answer should arrive once: {msgs:?}");
    assert_eq!(
        fallback_subagent_count, 0,
        "coordinator watcher must suppress duplicate <subagent state=\"completed\"> wake: {msgs:?}"
    );
}

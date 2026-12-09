//! Execution flags (`complex` grading, `heavy` subagent toggle, and
//! `heavy.primary` whole-file mode on primary agents) regression tests.

use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn complex_levels_and_max_depth_override_govern_depth_and_root_tools() {
    // 1. Complex Level 1 -> max_depth = 2, root retains direct `read` tool.
    let harness = Harness::new(
        vec![
            tool_script("c1", json!({"path": "note.txt"})),
            text_script("level 1 done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    std::fs::write(harness.work.join("note.txt"), "hello level 1\n").unwrap();

    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                metadata: Some(json!({
                    "flags": { "complex": { "enabled": true, "level": 1 } }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch level 1");

    harness.prompt("read note cleanly").await;

    let tools_used = recorded_tool_names(&harness).await;
    assert!(
        tools_used.contains(&"read".to_owned()),
        "Level 1 keeps root read: {tools_used:?}"
    );

    // 2. Explicit `metadata.maxDepth` is honored even when `subagentMode = basic`.
    let harness_depth = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness_depth
        .store
        .patch_session(
            &harness_depth.session,
            oc_store::SessionPatch {
                metadata: Some(json!({ "subagentMode": "basic", "maxDepth": 3 })),
                ..Default::default()
            },
        )
        .await
        .expect("patch maxDepth");
    let tool = subagent_tool(&harness_depth, "subagent");
    let d1 = tool
        .execute(
            &tool_context(&harness_depth, &harness_depth.session),
            json!({
                "agent": "general",
                "description": "d1",
                "prompt": "spawn deeper",
                "background": true,
            }),
        )
        .await
        .expect("depth 1 ok");
    let d1_id = d1.metadata.unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let d2 = tool
        .execute(
            &tool_context(&harness_depth, &d1_id),
            json!({
                "agent": "explore",
                "description": "d2",
                "prompt": "read deeper",
                "background": true,
            }),
        )
        .await
        .expect("explicit maxDepth=3 allows depth 2 even in basic mode");
    assert_eq!(d2.metadata.unwrap()["status"], "running");
}

#[tokio::test]
async fn heavy_subagent_toggle_and_primary_heavy_mode_read_whole_files() {
    // Prepare a 65 KB, 2500-line file (exceeds default 50 KB & 48 KB inline output cap).
    let mut big = String::new();
    for i in 1..=2_500 {
        let _ = writeln!(big, "line-{i:04}: {}", "y".repeat(30));
    }
    assert!(big.len() > 60_000);

    // 1. Primary Heavy mode (`flags.heavy.primary = true`) even at Complex Level 2
    // keeps `read` open on root AND delivers the full final line untruncated.
    let harness = Harness::new(
        vec![
            tool_script("r1", json!({"path": "big.rs"})),
            text_script("primary read whole file"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    std::fs::write(harness.work.join("big.rs"), &big).unwrap();
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 2 },
                        "heavy": { "enabled": true, "primary": true }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch heavy flags");

    harness.prompt("inspect big.rs in heavy primary mode").await;

    let messages = super::session_messages(&harness.store, &harness.session).await;
    let tool_part = messages
        .iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .find(|p| p["type"] == "tool" && p["name"] == "read")
        .expect("read tool part present");
    let state = &tool_part["state"];
    let content_text = state["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        content_text.contains("2500: line-2500:"),
        "Primary heavy mode must preserve whole file inline without 48KB spill truncation: tail={:?}",
        &content_text[content_text.len().saturating_sub(200)..]
    );
    assert_eq!(state["metadata"]["whole"], true);
    assert_eq!(state["metadata"]["truncated"], false);

    // 2. When `flags.heavy.enabled = false`, spawning `agent: "heavy"` is rejected.
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 2 },
                        "heavy": { "enabled": false, "primary": false }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("disable heavy");
    let spawn = subagent_tool(&harness, "subagent");
    let err = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "heavy",
                "description": "disabled",
                "prompt": "try heavy",
            }),
        )
        .await
        .expect_err("heavy spawn must fail when heavy flag is false");
    assert!(
        err.message.contains("HeavyAgentDisabledError"),
        "{}",
        err.message
    );
}

async fn recorded_tool_names(harness: &Harness) -> Vec<String> {
    let msgs = super::session_messages(&harness.store, &harness.session).await;
    msgs.iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .filter(|p| p["type"] == "tool")
        .filter_map(|p| p["name"].as_str().map(str::to_owned))
        .collect::<Vec<String>>()
}

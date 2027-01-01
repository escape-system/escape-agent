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
            escape_store::SessionPatch {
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
            escape_store::SessionPatch {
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

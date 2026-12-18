//! Partitioned subagent fan-out, atomic child-limit enforcement, and parameter
//! normalization.

use std::sync::Arc;

use escape_runtime::SubagentTools;
use serde_json::json;

use super::super::session_messages;
use crate::support::*;

#[tokio::test]
async fn subagent_partitions_spawns_disjoint_slices_and_collects_foreground() {
    let harness = Harness::new_with_setup(
        vec![
            text_script("slice 0 verified"),
            text_script("slice 1 verified"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false, "max_children": 4}}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(
                work.join("src/auth.rs"),
                "pub fn verify_user(u: &str) -> bool { !u.is_empty() }\n",
            )
            .unwrap();
            std::fs::write(
                work.join("src/billing.rs"),
                "pub fn charge_card(cents: u64) -> bool { cents > 0 }\n",
            )
            .unwrap();
        },
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let result = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "parallel module audit",
                "prompt": "Audit verify_user and charge_card modules for panics",
                "partitions": 2,
                "background": false,
            }),
        )
        .await
        .expect("partitioned foreground subagents");

    let output = result.output.expect("output");
    assert!(
        output.contains("<subagent-partition index=\"0\"")
            && output.contains("<subagent-partition index=\"1\""),
        "expected both partitions in combined output: {output}"
    );
    let meta = result.metadata.expect("metadata");
    assert_eq!(meta["status"], "completed");
    assert_eq!(meta["partitions"], 2);

    let children = harness
        .store
        .children(&harness.session)
        .await
        .expect("children");
    assert_eq!(children.len(), 2, "must spawn two partition workers");
    for child in &children {
        let row = harness
            .store
            .get_session(&child.id)
            .await
            .expect("session row")
            .expect("exists");
        assert_eq!(row["metadata"]["partition_count"], 2);
        assert!(row["metadata"]["partition_index"].is_number());
        let msgs = session_messages(&harness.store, &child.id).await;
        let user_text = msgs[0]["text"].as_str().unwrap_or_default();
        assert!(
            user_text.contains("<partition index="),
            "child must receive its <partition> slice: {user_text}"
        );
    }
}

#[tokio::test]
async fn subagent_partition_batch_enforces_child_limit_atomically() {
    let harness = Harness::new_with_setup(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"max_children_per_session": 2}}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("src/a.rs"), "pub fn alpha() {}\n").unwrap();
            std::fs::write(work.join("src/b.rs"), "pub fn beta() {}\n").unwrap();
            std::fs::write(work.join("src/c.rs"), "pub fn gamma() {}\n").unwrap();
        },
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let err = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "too many partitions",
                "prompt": "Audit alpha beta gamma",
                "partitions": 3,
                "background": true,
            }),
        )
        .await
        .expect_err("batch exceeding max_children_per_session must fail atomically");
    assert!(
        err.message.contains("SpawnLimit")
            || err.message.contains("limit")
            || err.message.contains("maximum"),
        "unexpected error: {}",
        err.message
    );
    let children = harness
        .store
        .children(&harness.session)
        .await
        .expect("children");
    assert_eq!(children.len(), 0, "no partial children may be created");
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn subagent_normalizes_combined_partition_parameters() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let model = crate::support::ScriptedModel::new(vec![
        crate::support::text_script("batch slice A"),
        crate::support::text_script("batch slice B"),
        crate::support::text_script("manual slice 0"),
        crate::support::text_script("manual slice 1"),
    ]);
    let runtime = escape_runtime::Runtime::new_with_model_client(harness.config.clone(), model);
    let tool = SubagentTools::new(runtime.clone()).registry();
    let subagent = tool.get("subagent").expect("subagent tool");
    let ctx = tool_context(&harness, &harness.session);

    // 1. Redundant matching `partitions` + `partition_count` runs batch partitioned spawn cleanly.
    let batch = subagent
        .execute(
            &ctx,
            json!({
                "description": "batch redundant count",
                "prompt": "inspect crates/escape-subagents and crates/escape-types",
                "partitions": 2,
                "partition_count": 2,
                "background": false,
            }),
        )
        .await
        .expect("matching partitions and partition_count succeeds");
    assert_eq!(batch.metadata.as_ref().expect("meta")["partitions"], 2);

    // 2. `partitions` + `partition_index` (without `partition_count`) spawns a single manual slice.
    let slice0 = subagent
        .execute(
            &ctx,
            json!({
                "description": "slice 0 via partitions",
                "prompt": "inspect crates/escape-subagents and crates/escape-types",
                "partitions": 2,
                "partition_index": 0,
                "background": false,
            }),
        )
        .await
        .expect("partitions + partition_index normalizes to manual slice");
    assert_eq!(
        slice0.metadata.as_ref().expect("meta")["status"],
        "completed"
    );

    // 3. Matching `partitions` + `partition_index` + `partition_count` spawns a single manual slice.
    let slice1 = subagent
        .execute(
            &ctx,
            json!({
                "description": "slice 1 combined",
                "prompt": "inspect crates/escape-subagents and crates/escape-types",
                "partitions": 2,
                "partition_index": 1,
                "partition_count": 2,
                "background": false,
            }),
        )
        .await
        .expect("matching partitions + partition_index + partition_count succeeds");
    assert_eq!(
        slice1.metadata.as_ref().expect("meta")["status"],
        "completed"
    );

    // 4. Conflicting numbers still fail explicitly.
    let conflict = subagent
        .execute(
            &ctx,
            json!({
                "description": "conflicting counts",
                "prompt": "work",
                "partitions": 3,
                "partition_count": 2,
                "background": false,
            }),
        )
        .await
        .expect_err("conflicting partition counts must fail");
    assert!(
        conflict.message.contains("does not match partition_count"),
        "{}",
        conflict.message
    );
}

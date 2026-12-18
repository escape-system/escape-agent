//! Frozen harness orchestration rules: organizer nesting/level gate and
//! foreman singleton.

use std::sync::Arc;

use escape_runtime::SubagentTools;
use serde_json::json;

use super::harness_helpers::{
    denial_alternative, denial_reason, enable_l4, patch_complex_level, tree_len,
};
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn organizer_level_gate_nesting_and_multiple_root_instances() {
    let harness = Harness::new(
        vec![
            text_script("org1 done"),
            text_script("org2 done"),
            text_script("worker done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let root_ctx = tool_context(&harness, &harness.session);

    // Default/below-L4 roots cannot open organizer.
    let denied = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org", "prompt": "go", "background": false}),
        )
        .await
        .expect_err("organizer requires Complex Level 4");
    assert_eq!(denial_reason(&denied), "organizer_level_required");
    assert!(
        denied.message.contains("SpawnForbiddenError")
            && denied
                .message
                .contains("reason_code=organizer_level_required"),
        "{}",
        denied.message
    );
    assert!(
        denial_alternative(&denied).contains("enable /complex 4 and open organizer from root"),
        "{}",
        denial_alternative(&denied)
    );
    assert_eq!(tree_len(&harness.store, &harness.session).await, 1);

    patch_complex_level(&harness, 3).await;
    let l3 = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org", "prompt": "go", "background": false}),
        )
        .await
        .expect_err("Complex Level 3 remains below organizer gate");
    assert_eq!(denial_reason(&l3), "organizer_level_required");

    enable_l4(&harness).await;
    let mut org_ids = Vec::new();
    for _ in 0..2 {
        let ok = spawn
            .execute(
                &root_ctx,
                json!({"agent": "organizer", "description": "org", "prompt": "go", "background": false}),
            )
            .await
            .expect("root opens multiple organizer instances at L4");
        org_ids.push(
            ok.metadata.expect("meta")["sessionID"]
                .as_str()
                .expect("id")
                .to_owned(),
        );
    }
    assert_ne!(org_ids[0], org_ids[1]);
    assert_eq!(tree_len(&harness.store, &harness.session).await, 3);

    let org_ctx = tool_context(&harness, &org_ids[0]);
    for requested in ["organizer", " Organizer "] {
        let nested = spawn
            .execute(
                &org_ctx,
                json!({"agent": requested, "description": "nested", "prompt": "no", "background": true}),
            )
            .await
            .expect_err("organizer cannot spawn organizer");
        assert_eq!(denial_reason(&nested), "organizer_nesting_denied");
        assert!(
            nested
                .message
                .contains("reason_code=organizer_nesting_denied")
                && denial_alternative(&nested).contains("root")
                && denial_alternative(&nested).contains("coordinator"),
            "{} / {}",
            nested.message,
            denial_alternative(&nested)
        );
    }

    let worker = spawn
        .execute(
            &org_ctx,
            json!({"agent": "general", "description": "worker", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer spawns worker");
    let worker_id = worker.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();

    // Continuation agent/role changes cannot turn a worker into a nested organizer.
    let agent_change = spawn
        .execute(
            &org_ctx,
            json!({"sessionID": worker_id, "agent": "organizer", "description": "nested", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("continuation agent change to organizer denied");
    assert_eq!(denial_reason(&agent_change), "organizer_nesting_denied");
    let role_change = spawn
        .execute(
            &org_ctx,
            json!({"sessionID": worker_id, "agent": "general", "role": "coordinator", "description": "nested", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("continuation role change to coordinator denied");
    assert_eq!(denial_reason(&role_change), "organizer_nesting_denied");
    assert_eq!(tree_len(&harness.store, &harness.session).await, 4);

    // Below-L4 continuation and partition expansion of organizer are denied.
    patch_complex_level(&harness, 2).await;
    let cont = spawn
        .execute(
            &root_ctx,
            json!({"sessionID": org_ids[0], "description": "again", "prompt": "again", "background": true}),
        )
        .await
        .expect_err("below-L4 organizer continuation denied");
    assert_eq!(denial_reason(&cont), "organizer_level_required");
    let partitioned = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "orgs", "prompt": "go", "partitions": 2, "background": true}),
        )
        .await
        .expect_err("below-L4 organizer partition denied");
    assert_eq!(denial_reason(&partitioned), "organizer_level_required");
    assert_eq!(tree_len(&harness.store, &harness.session).await, 4);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn foreman_is_singleton_across_root_peer_attached_partition_and_restart() {
    let harness = Harness::new(
        vec![
            text_script("organizer ready"),
            text_script("foreman ready"),
            text_script("foreman continued"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let root_ctx = tool_context(&harness, &harness.session);
    let org = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer at L4");
    let org_id = org.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let org_ctx = tool_context(&harness, &org_id);
    let foreman = spawn
        .execute(
            &org_ctx,
            json!({"agent": "foreman", "description": "belt", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer spawns first foreman");
    let foreman_id = foreman.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let node = harness
        .store
        .session_node(&foreman_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(node.parent_id.as_deref(), Some(harness.session.as_str()));
    assert_eq!(node.depth, 1);

    for ctx in [root_ctx.clone(), org_ctx.clone()] {
        let denied = spawn
            .execute(
                &ctx,
                json!({"agent": "foreman", "description": "second", "prompt": "no", "background": true}),
            )
            .await
            .expect_err("second foreman denied across root and coordinator");
        assert_eq!(denial_reason(&denied), "foreman_exists");
        assert!(
            denied.message.contains(&foreman_id)
                && denied
                    .message
                    .contains(&format!("subagent(sessionID=\"{foreman_id}\")")),
            "{}",
            denied.message
        );
        assert!(
            denial_alternative(&denied).contains(&foreman_id),
            "{}",
            denial_alternative(&denied)
        );
    }

    // Continuing the existing foreman is allowed.
    spawn
        .execute(
            &root_ctx,
            json!({"sessionID": foreman_id, "description": "continue", "prompt": "next", "background": false}),
        )
        .await
        .expect("continue existing foreman");

    // Partition expansion of foreman is denied.
    let partitioned = spawn
        .execute(
            &root_ctx,
            json!({"agent": "foreman", "description": "belts", "prompt": "no", "partitions": 2, "background": true}),
        )
        .await
        .expect_err("foreman partition expansion denied");
    assert_eq!(denial_reason(&partitioned), "foreman_exists");

    // Singleton survives a restart (store-backed, no in-memory cache).
    let restarted = harness.restart();
    let restarted_spawn = SubagentTools::new(restarted)
        .registry()
        .get("subagent")
        .cloned()
        .expect("subagent");
    let after_restart = restarted_spawn
        .execute(
            &root_ctx,
            json!({"agent": "foreman", "description": "after restart", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("foreman singleton survives restart");
    assert_eq!(denial_reason(&after_restart), "foreman_exists");
    assert!(after_restart.message.contains(&foreman_id));

    // Archiving the foreman frees the singleton slot.
    harness
        .store
        .patch_session(
            &foreman_id,
            escape_store::SessionPatch {
                archived: Some(true),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("archive foreman");
    restarted_spawn
        .execute(
            &root_ctx,
            json!({"agent": "foreman", "description": "replacement", "prompt": "go", "background": true}),
        )
        .await
        .expect("archived foreman no longer blocks replacement");

    // Partition expansion in a fresh tree still denies before spawning.
    let fresh = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let fresh_spawn = subagent_tool(&fresh, "subagent");
    let fresh_partition = fresh_spawn
        .execute(
            &tool_context(&fresh, &fresh.session),
            json!({"agent": "foreman", "description": "belts", "prompt": "no", "partitions": 2, "background": true}),
        )
        .await
        .expect_err("foreman partition denied without existing foreman");
    assert_eq!(denial_reason(&fresh_partition), "foreman_exists");
    assert_eq!(tree_len(&fresh.store, &fresh.session).await, 1);
}

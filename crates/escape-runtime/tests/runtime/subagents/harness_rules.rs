//! Frozen harness orchestration rules: organizer nesting/level gate,
//! multi-instance foreman enablement/nesting, and per-class foreman isolation.

use std::sync::Arc;

use escape_runtime::BoxTools;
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
async fn foreman_is_multi_instance_toggle_gated_partitionable_and_cannot_nest() {
    let harness = Harness::new(
        vec![
            text_script("organizer A ready"),
            text_script("organizer B ready"),
            text_script("foreman A ready"),
            text_script("foreman B ready"),
            text_script("foreman root ready"),
            text_script("foreman continued"),
            text_script("foreman part 0"),
            text_script("foreman part 1"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");
    let root_ctx = tool_context(&harness, &harness.session);

    // Two distinct class organizers (e.g. Class A research, Class B implementation).
    let research_org_id = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "class A research", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer A")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let coding_org_id = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "class B coding", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer B")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let research_ctx = tool_context(&harness, &research_org_id);
    let coding_ctx = tool_context(&harness, &coding_org_id);

    // Share cross-class state via tree context box.
    let boxes = BoxTools::new(harness.runtime.clone()).registry();
    boxes
        .get("box_write")
        .expect("box_write")
        .execute(
            &research_ctx,
            json!({"key": "class-a-notes", "scope": "tree", "content": "parser owns decode"}),
        )
        .await
        .expect("class A writes tree box");
    let handoff = boxes
        .get("box_read")
        .expect("box_read")
        .execute(&coding_ctx, json!({"key": "class-a-notes"}))
        .await
        .expect("class B reads tree box");
    assert!(
        handoff
            .output
            .unwrap_or_default()
            .contains("parser owns decode"),
        "cross-class handoff through tree box must succeed"
    );

    // Each class organizer opens its own foreman, attached onto root with coordinatorID.
    let research_belt_id = spawn
        .execute(
            &research_ctx,
            json!({"agent": "foreman", "description": "belt A", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer A spawns foreman A")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let coding_belt_id = spawn
        .execute(
            &coding_ctx,
            json!({"agent": "foreman", "description": "belt B", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer B spawns foreman B")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    assert_ne!(research_belt_id, coding_belt_id);
    let research_belt = harness
        .store
        .get_session(&research_belt_id)
        .await
        .expect("get research belt")
        .expect("research belt present");
    let coding_belt = harness
        .store
        .get_session(&coding_belt_id)
        .await
        .expect("get coding belt")
        .expect("coding belt present");
    assert_eq!(research_belt["metadata"]["coordinatorID"], research_org_id);
    assert_eq!(coding_belt["metadata"]["coordinatorID"], coding_org_id);

    // Topic gating still applies across multi-instance foremen.
    let missing_topic = talk
        .execute(
            &research_ctx,
            json!({"to": research_belt_id, "kind": "note", "text": "check build"}),
        )
        .await
        .expect_err("organizer->foreman still requires topic");
    assert_eq!(denial_reason(&missing_topic), "conveyor_topic_required");
    talk.execute(
        &research_ctx,
        json!({"to": research_belt_id, "kind": "note", "text": "check build", "topic": "build"}),
    )
    .await
    .expect("organizer->foreman with topic succeeds");

    // Root may also open its own peer foreman alongside class foremen.
    let foreman_root_id = spawn
        .execute(
            &root_ctx,
            json!({"agent": "foreman", "description": "root belt", "prompt": "go", "background": false}),
        )
        .await
        .expect("root spawns peer foreman")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let froot_node = harness
        .store
        .session_node(&foreman_root_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(
        froot_node.peer_id.as_deref(),
        Some(harness.session.as_str())
    );
    assert_eq!(froot_node.depth, 0);

    // Continuing an existing foreman works.
    spawn
        .execute(
            &root_ctx,
            json!({"sessionID": research_belt_id, "description": "continue", "prompt": "next", "background": false}),
        )
        .await
        .expect("continue existing foreman");

    // Nested foreman -> foreman spawn and continuation are both denied.
    let belt_ctx = tool_context(&harness, &research_belt_id);
    let nested_spawn = spawn
        .execute(
            &belt_ctx,
            json!({"agent": "foreman", "description": "nested", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("foreman cannot spawn another foreman");
    assert_eq!(denial_reason(&nested_spawn), "foreman_nesting_denied");
    let nested_self_cont = spawn
        .execute(
            &belt_ctx,
            json!({"sessionID": research_belt_id, "agent": "foreman", "description": "nested cont", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("foreman cannot continue another foreman via sessionID");
    assert_eq!(denial_reason(&nested_self_cont), "foreman_nesting_denied");
    // Cross-class sibling write remains rejected by write scope policy.
    let cross_belt_err = spawn
        .execute(
            &belt_ctx,
            json!({"sessionID": coding_belt_id, "description": "cross belt", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("foreman cannot continue sibling class foreman");
    assert!(
        cross_belt_err.message.contains("WriteScopeError"),
        "expected WriteScopeError, got: {}",
        cross_belt_err.message
    );

    // Partition expansion on foreman succeeds when enabled (no singleton cap).
    let partitioned = spawn
        .execute(
            &root_ctx,
            json!({"agent": "foreman", "description": "belts", "prompt": "go", "partitions": 2, "background": true}),
        )
        .await
        .expect("foreman partition expansion succeeds when enabled");
    let part_meta = partitioned.metadata.expect("meta");
    let sessions = part_meta["sessions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !sessions.is_empty() && part_meta["partitions"].as_u64() == Some(sessions.len() as u64),
        "expected valid partitioned foreman sessions: {part_meta:?}"
    );

    // Disabling foreman via SessionFlags denies spawn, continue, and partitions (and survives restart).
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "foreman": { "enabled": false }
                    }
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("disable foreman");
    let restarted = harness.restart();
    let restarted_spawn = escape_runtime::SubagentTools::new(restarted)
        .registry()
        .get("subagent")
        .cloned()
        .expect("subagent");
    for call in [
        json!({"agent": "foreman", "description": "disabled", "prompt": "no", "background": true}),
        json!({"sessionID": research_belt_id, "description": "disabled cont", "prompt": "no", "background": true}),
        json!({"agent": "foreman", "description": "disabled part", "prompt": "no", "partitions": 2, "background": true}),
    ] {
        let err = restarted_spawn
            .execute(&root_ctx, call)
            .await
            .expect_err("disabled foreman must fail across restart");
        assert_eq!(denial_reason(&err), "foreman_disabled");
    }

    // Basic mode (default) auto-disables foreman; explicit foreman.enabled=true overrides it.
    let fresh = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let fresh_spawn = subagent_tool(&fresh, "subagent");
    let basic_denied = fresh_spawn
        .execute(
            &tool_context(&fresh, &fresh.session),
            json!({"agent": "foreman", "description": "basic belt", "prompt": "no", "background": true}),
        )
        .await
        .expect_err("basic mode auto-disables foreman");
    assert_eq!(denial_reason(&basic_denied), "foreman_disabled");
    assert_eq!(tree_len(&fresh.store, &fresh.session).await, 1);

    fresh
        .store
        .patch_session(
            &fresh.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": false, "level": 0 },
                        "foreman": { "enabled": true }
                    }
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("enable foreman explicitly in basic mode");
    let overridden = fresh_spawn
        .execute(
            &tool_context(&fresh, &fresh.session),
            json!({"agent": "foreman", "description": "basic belt", "prompt": "go", "background": true}),
        )
        .await
        .expect("explicit foreman override allows spawn in basic mode");
    assert!(overridden.metadata.expect("meta")["sessionID"].is_string());
}

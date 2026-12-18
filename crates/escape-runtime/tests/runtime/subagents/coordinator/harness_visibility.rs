//! Key/roster visibility for organizer/foreman selections, mechanical prompt
//! ownership, and shared tree context boxes across peer organizers.

use std::sync::Arc;

use escape_runtime::BoxTools;
use serde_json::{Value, json};

use super::helpers::{enable_l4, seed_selectable_catalog_and_creds};
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn key_health_and_roster_expose_organizer_foreman_model_and_active_credential() {
    let harness = Harness::new(
        vec![
            text_script("organizer ready"),
            text_script("foreman ready"),
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": { "background_default": false },
            "agents": {
                "organizer": { "model": "test/beta" },
                "foreman": { "model": "test/alpha" }
            }
        }),
        None,
    )
    .await;
    seed_selectable_catalog_and_creds(&harness).await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let root_ctx = tool_context(&harness, &harness.session);
    let org_id = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org", "prompt": "go", "background": false}),
        )
        .await
        .expect("organizer")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();
    let foreman_id = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({"agent": "foreman", "description": "belt", "prompt": "go", "background": false}),
        )
        .await
        .expect("foreman")
        .metadata
        .expect("meta")["sessionID"]
        .as_str()
        .expect("id")
        .to_owned();

    harness.prompt("inspect resources").await;
    let requests = harness.model.requests();
    let kh_request = requests
        .iter()
        .rev()
        .find(|request| request_tool_result(request, 0).contains("agentSelections"))
        .expect("key_health result with agentSelections");
    let kh_text = request_tool_result(kh_request, 0);
    assert!(
        !kh_text.contains("sk-test"),
        "never key material: {kh_text}"
    );
    let kh: Value = serde_json::from_str(&kh_text).expect("json");
    assert_eq!(kh["agentModels"]["organizer"], "test/beta");
    let organizer = &kh["agentSelections"]["organizer"];
    assert_eq!(organizer["model"], "test/beta");
    assert_eq!(organizer["sessionID"], org_id.as_str());
    assert_eq!(organizer["credentialID"], "cred_test");
    assert_eq!(organizer["credentialLabel"], "test");
    let foreman = &kh["agentSelections"]["foreman"];
    assert_eq!(foreman["model"], "test/alpha");
    assert_eq!(foreman["sessionID"], foreman_id.as_str());
    assert_eq!(foreman["credentialID"], "cred_test");
    assert_eq!(foreman["credentialLabel"], "test");

    let roster = subagent_tool(&harness, "roster");
    let roster_out = roster.execute(&root_ctx, json!({})).await.expect("roster");
    let body: Value = serde_json::from_str(&roster_out.output.expect("output")).expect("json");
    let entries = body["children"].as_array().expect("children");
    let org_entry = entries
        .iter()
        .find(|entry| entry["id"] == org_id.as_str())
        .expect("organizer roster entry");
    assert_eq!(org_entry["model"], "test/beta");
    assert_eq!(org_entry["credentialID"], "cred_test");
    assert_eq!(org_entry["credentialLabel"], "test");
    let foreman_entry = entries
        .iter()
        .find(|entry| entry["id"] == foreman_id.as_str())
        .expect("foreman roster entry");
    assert_eq!(foreman_entry["model"], "test/alpha");
    assert_eq!(foreman_entry["credentialID"], "cred_test");
    assert_eq!(foreman_entry["credentialLabel"], "test");
}

#[tokio::test]
async fn organizer_and_foreman_prompts_assign_mechanical_work_to_runtime() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let organizer = harness.config.config.agent("organizer").expect("organizer");
    let organizer_prompt = organizer["system"].as_str().unwrap_or_default();
    assert!(
        organizer_prompt.contains("Mechanical orchestration belongs to the runtime")
            && organizer_prompt.contains("allow_peers")
            && organizer_prompt.contains("topic")
            && organizer_prompt.contains("context boxes")
            && organizer_prompt.contains("MUST NOT spawn or continue another `organizer`"),
        "organizer prompt must explain runtime ownership and harness rules: {organizer_prompt}"
    );
    assert!(
        !organizer_prompt.contains("Inspect resources FIRST")
            && !organizer_prompt.contains("selects selectable models & healthy keys"),
        "manual key-selection instructions removed: {organizer_prompt}"
    );
    let foreman = harness.config.config.agent("foreman").expect("foreman");
    let foreman_prompt = foreman["system"].as_str().unwrap_or_default();
    assert!(
        foreman_prompt.contains("Multiple `foreman` sessions may coexist")
            && foreman_prompt.contains("foreman_nesting_denied")
            && foreman_prompt.contains("topic")
            && foreman_prompt.contains("runtime owns conveyor"),
        "foreman prompt must explain multi-instance/nesting/topic/runtime ownership: {foreman_prompt}"
    );
}

#[tokio::test]
async fn two_peer_organizers_share_tree_context_boxes_for_phase_handoff() {
    let harness = Harness::new(
        vec![text_script("phase 1 ready"), text_script("phase 2 ready")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let root_ctx = tool_context(&harness, &harness.session);
    let mut organizers = Vec::new();
    for _ in 0..2 {
        let out = spawn
            .execute(
                &root_ctx,
                json!({"agent": "organizer", "description": "phase", "prompt": "go", "background": false}),
            )
            .await
            .expect("peer organizer");
        organizers.push(
            out.metadata.expect("meta")["sessionID"]
                .as_str()
                .expect("id")
                .to_owned(),
        );
    }
    for id in &organizers {
        let node = harness
            .store
            .session_node(id)
            .await
            .expect("node")
            .expect("present");
        assert_eq!(node.root_id, harness.session);
        assert_eq!(node.peer_id.as_deref(), Some(harness.session.as_str()));
        assert_eq!(node.depth, 0);
    }

    let boxes = BoxTools::new(harness.runtime.clone()).registry();
    let write = boxes.get("box_write").expect("box_write");
    let read = boxes.get("box_read").expect("box_read");
    write
        .execute(
            &tool_context(&harness, &organizers[0]),
            json!({
                "key": "phase-handoff",
                "scope": "tree",
                "content": "phase 1 findings: parser B owns wire decoding"
            }),
        )
        .await
        .expect("phase 1 organizer writes tree box");
    let read_out = read
        .execute(
            &tool_context(&harness, &organizers[1]),
            json!({"key": "phase-handoff"}),
        )
        .await
        .expect("phase 2 organizer reads shared tree box");
    let output = read_out.output.expect("output");
    assert!(
        output.contains("phase 1 findings: parser B owns wire decoding"),
        "peer organizers must share tree boxes across root_id: {output}"
    );
    assert_eq!(read_out.metadata.expect("meta")["scope"], "tree");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn session_selections_list_all_live_organizers_and_foremen() {
    let harness = Harness::new(
        vec![
            text_script("org a ready"),
            text_script("org b ready"),
            text_script("belt a ready"),
            text_script("belt b ready"),
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": { "background_default": false },
            "agents": {
                "organizer": { "model": "test/beta" },
                "foreman": { "model": "test/alpha" }
            }
        }),
        None,
    )
    .await;
    seed_selectable_catalog_and_creds(&harness).await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let root_ctx = tool_context(&harness, &harness.session);

    let org_a = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "Class A", "prompt": "go", "background": false}),
        )
        .await
        .expect("org a")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let org_b = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "Class B", "prompt": "go", "background": false}),
        )
        .await
        .expect("org b")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let belt_a = spawn
        .execute(
            &tool_context(&harness, &org_a),
            json!({"agent": "foreman", "description": "Belt A", "prompt": "go", "background": false}),
        )
        .await
        .expect("belt a")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let belt_b = spawn
        .execute(
            &tool_context(&harness, &org_b),
            json!({"agent": "foreman", "description": "Belt B", "prompt": "go", "background": false}),
        )
        .await
        .expect("belt b")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();

    harness.prompt("inspect coordinators").await;
    let kh_request = harness
        .model
        .requests()
        .into_iter()
        .rev()
        .find(|request| request_tool_result(request, 0).contains("sessionSelections"))
        .expect("key_health result with sessionSelections");
    let raw = request_tool_result(&kh_request, 0);
    assert!(!raw.contains("sk-test"), "never key material: {raw}");
    assert!(!raw.contains(":null"), "omit unset fields: {raw}");
    let kh: Value = serde_json::from_str(&raw).expect("json");

    // Backwards-compatible `agentSelections` keeps both role keys.
    assert!(kh["agentSelections"]["organizer"]["sessionID"].is_string());
    assert!(kh["agentSelections"]["foreman"]["sessionID"].is_string());

    let sessions = kh["sessionSelections"]
        .as_array()
        .expect("sessionSelections array");
    assert_eq!(sessions.len(), 4, "all 4 live coordinators: {sessions:?}");
    let find = |id: &str| {
        sessions
            .iter()
            .find(|s| s["sessionID"] == id)
            .cloned()
            .expect("session entry")
    };
    let a = find(&org_a);
    assert_eq!(a["agent"], "organizer");
    assert_eq!(a["peerID"], harness.session);
    assert_eq!(a["model"], "test/beta");
    assert_eq!(a["credentialID"], "cred_test");
    assert_eq!(a["credentialLabel"], "test");

    let b = find(&org_b);
    assert_eq!(b["agent"], "organizer");
    assert_eq!(b["peerID"], harness.session);
    assert_eq!(b["model"], "test/beta");

    let fa = find(&belt_a);
    assert_eq!(fa["agent"], "foreman");
    assert_eq!(fa["coordinatorID"], org_a);
    assert_eq!(fa["model"], "test/alpha");
    assert_eq!(fa["credentialLabel"], "test");

    let fb = find(&belt_b);
    assert_eq!(fb["agent"], "foreman");
    assert_eq!(fb["coordinatorID"], org_b);
    assert_eq!(fb["model"], "test/alpha");
    assert_eq!(fb["credentialLabel"], "test");
}

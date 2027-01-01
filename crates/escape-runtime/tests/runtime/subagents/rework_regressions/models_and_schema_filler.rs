use std::sync::Arc;

use serde_json::{Value, json};

use super::harness_helpers::{denial_reason, enable_l4};
use crate::support::*;

fn chat_entry(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "type": "chat",
        "name": name,
        "release_date": "2026-01-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "temperature": true},
        "limit": {"context": 100_000, "output": 16_000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {
            "chat-completions": {
                "base_url": "http://unused.invalid",
                "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
            }
        }
    })
}

async fn seed_multi_provider_catalog(harness: &Harness) {
    let custom = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha"),
                "beta": chat_entry("beta", "Beta"),
                "unlisted": chat_entry("unlisted", "Unlisted"),
                "hidden-one": chat_entry("hidden-one", "Hidden One"),
            }
        },
        "fireworks-ai": {
            "id": "fireworks-ai",
            "name": "Fireworks AI",
            "env": ["FIREWORKS_API_KEY"],
            "models": {
                "deepseek-v4-flash": chat_entry("deepseek-v4-flash", "DeepSeek V4 Flash"),
                "qwen3-coder": chat_entry("qwen3-coder", "Qwen3 Coder"),
            }
        }
    });
    harness
        .config
        .catalog
        .replace(escape_llm::Catalog::from_snapshot(&custom.to_string()).expect("custom catalog"));
    for (id, int_id) in [("cred_test", "test"), ("cred_fw", "fireworks-ai")] {
        harness
            .store
            .create_credential(escape_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: json!({"type": "key", "key": "sk-test-secret"}),
                active: Some(true),
            })
            .await
            .expect("cred");
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn default_key_health_exposes_all_connected_models_with_query_and_blank_provider() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "key_health",
                "call_kh_all",
                json!({"provider": "", "include_models": true}),
            ),
            named_tool_script("key_health", "call_kh_query", json!({"query": "deepseek"})),
            named_tool_script(
                "key_health",
                "call_kh_curated",
                json!({"include_models": true, "curated_only": true}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "models": {
                "chain": ["test/beta"],
                "favorites": ["test/alpha"],
                "hidden": ["test/hidden-one"]
            }
        }),
        None,
    )
    .await;
    seed_multi_provider_catalog(&harness).await;

    harness.prompt("inspect connected models").await;
    let requests = harness.model.requests();

    // 1. Default (`restrict_coordinators: false`) + blank `provider: ""` exposes
    // ALL connected non-hidden models across both providers (favorites/chain first).
    let kh_all: Value =
        serde_json::from_str(&request_tool_result(&requests[1], 0)).expect("kh_all json");
    assert_eq!(kh_all["currentSession"]["model"], "test/alpha");
    let providers = kh_all["providers"].as_array().expect("providers");
    let fw = providers
        .iter()
        .find(|p| p["providerID"] == "fireworks-ai")
        .expect("fireworks-ai visible even when models.chain only lists test/beta");
    let fw_refs: Vec<&str> = fw["models"]
        .as_array()
        .expect("fw models")
        .iter()
        .filter_map(|m| m["ref"].as_str())
        .collect();
    assert!(
        fw_refs.contains(&"fireworks-ai/deepseek-v4-flash"),
        "{fw_refs:?}"
    );
    assert!(fw_refs.contains(&"fireworks-ai/qwen3-coder"), "{fw_refs:?}");
    let test_refs: Vec<&str> = providers
        .iter()
        .find(|p| p["providerID"] == "test")
        .expect("test")["models"]
        .as_array()
        .expect("test models")
        .iter()
        .filter_map(|m| m["ref"].as_str())
        .collect();
    assert!(test_refs.contains(&"test/unlisted"), "{test_refs:?}");
    assert!(
        !test_refs.contains(&"test/hidden-one"),
        "hidden stays hidden"
    );

    // 2. `query: "deepseek"` implies `include_models: true` and filters down to deepseek.
    let kh_query: Value =
        serde_json::from_str(&request_tool_result(&requests[2], 1)).expect("kh_query json");
    let query_providers = kh_query["providers"].as_array().expect("query providers");
    let fw_q = query_providers
        .iter()
        .find(|p| p["providerID"] == "fireworks-ai")
        .expect("fireworks-ai matched");
    let fw_q_refs: Vec<&str> = fw_q["models"]
        .as_array()
        .expect("fw query models")
        .iter()
        .filter_map(|m| m["ref"].as_str())
        .collect();
    assert_eq!(fw_q_refs, vec!["fireworks-ai/deepseek-v4-flash"]);

    // 3. Explicit `curated_only: true` narrows back to favorites/chain.
    let kh_curated: Value =
        serde_json::from_str(&request_tool_result(&requests[3], 2)).expect("kh_curated json");
    let curated_test_refs: Vec<&str> = kh_curated["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["providerID"] == "test")
        .expect("test")["models"]
        .as_array()
        .expect("test curated models")
        .iter()
        .filter_map(|m| m["ref"].as_str())
        .collect();
    assert_eq!(curated_test_refs, vec!["test/alpha", "test/beta"]);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn subagent_model_switches_existing_tree_defaults_and_enforces_scope() {
    let harness = Harness::new(
        vec![
            text_script("worker 1 done"),
            text_script("worker 2 done"),
            text_script("org A done"),
            text_script("org B done"),
            text_script("org B worker done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    seed_multi_provider_catalog(&harness).await;
    enable_l4(&harness).await;

    let spawn = subagent_tool(&harness, "subagent");
    let model_tool = subagent_tool(&harness, "subagent_model");
    let root_ctx = tool_context(&harness, &harness.session);

    // 1. Unknown model returns fuzzy suggestions instead of an opaque error.
    let typo_err = model_tool
        .execute(&root_ctx, json!({"model": "fireworks-ai/deepseek-v4"}))
        .await
        .expect_err("unknown model must fail with suggestion");
    assert!(
        typo_err.message.contains("deepseek-v4-flash"),
        "expected fuzzy suggestion in error: {}",
        typo_err.message
    );

    // 2. Root sets session-tree default subagent model -> future spawns inherit it!
    let set_default = model_tool
        .execute(
            &root_ctx,
            json!({"model": "fireworks-ai/deepseek-v4-flash"}),
        )
        .await
        .expect("set tree default");
    let set_meta = set_default.metadata.expect("meta");
    assert_eq!(
        set_meta["subagentModelOverrides"]["default"],
        "fireworks-ai/deepseek-v4-flash"
    );

    let w1 = spawn
        .execute(
            &root_ctx,
            json!({"agent": "general", "description": "w1", "prompt": "go", "background": false}),
        )
        .await
        .expect("spawn w1");
    let w1_meta = w1.metadata.expect("w1 meta");
    let w1_id = w1_meta["sessionID"].as_str().expect("w1 id").to_owned();
    assert_eq!(w1_meta["model"]["providerID"], "fireworks-ai");
    assert_eq!(w1_meta["model"]["id"], "deepseek-v4-flash");
    assert_eq!(w1_meta["modelSource"], "default");

    // 3. Switch existing idle subagent directly via `session_ids` without prompting it.
    let switched = model_tool
        .execute(&root_ctx, json!({"model": "self", "session_ids": [w1_id]}))
        .await
        .expect("switch w1 to self (test/alpha)");
    let sw_meta = switched.metadata.expect("sw meta");
    assert_eq!(sw_meta["model"], "test/alpha");
    assert_eq!(
        sw_meta["updatedSessions"]
            .as_array()
            .expect("updatedSessions")
            .len(),
        1
    );
    let w1_row = harness
        .store
        .get_session(&w1_id)
        .await
        .expect("get w1")
        .expect("present");
    assert_eq!(w1_row["model"]["providerID"], "test");
    assert_eq!(w1_row["model"]["id"], "alpha");

    // 4. Clear tree default override -> next spawn falls back to parent (`test/alpha`).
    model_tool
        .execute(&root_ctx, json!({"model": "clear"}))
        .await
        .expect("clear overrides");
    let w2 = spawn
        .execute(
            &root_ctx,
            json!({"agent": "general", "description": "w2", "prompt": "go", "background": false}),
        )
        .await
        .expect("spawn w2");
    assert_eq!(w2.metadata.expect("w2 meta")["model"]["id"], "alpha");

    // 5. Multi-organizer isolation: Org A cannot switch Org B's worker.
    let org_a = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org A", "prompt": "go", "background": false}),
        )
        .await
        .expect("org A")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let org_b = spawn
        .execute(
            &root_ctx,
            json!({"agent": "organizer", "description": "org B", "prompt": "go", "background": false}),
        )
        .await
        .expect("org B")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let b_worker = spawn
        .execute(
            &tool_context(&harness, &org_b),
            json!({"agent": "general", "description": "b worker", "prompt": "go", "background": false}),
        )
        .await
        .expect("b worker")
        .metadata
        .unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let cross_err = model_tool
        .execute(
            &tool_context(&harness, &org_a),
            json!({"model": "test/beta", "session_ids": [b_worker]}),
        )
        .await
        .expect_err("org A must not switch org B's worker");
    assert!(
        cross_err.message.contains("WriteScopeError"),
        "{}",
        cross_err.message
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn fireworks_strict_schema_all_keys_filler_passes_subagent_continue_and_fresh_spawn() {
    // End-to-end turn test: simulates Fireworks DeepSeek grammar decoder emitting
    // EVERY optional property of `subagent` including `partitions: 2,
    // partition_index: 0, partition_count: 2` on both a fresh spawn and a
    // `sessionID` continuation!
    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_fresh",
                json!({
                    "agent": "general",
                    "description": "fresh worker",
                    "prompt": "step 1",
                    "model": "",
                    "key": "",
                    "lane": "",
                    "group": "",
                    "sessionID": "",
                    "role": "worker",
                    "background": false,
                    "force_new": false,
                    "partitions": 2,
                    "partition_index": 0,
                    "partition_count": 2,
                    "allow_peers": [""],
                    "capabilities": [""],
                    "spawn": {"allow": false, "attach": "child", "max_depth": 0},
                    "expectation": expectation()
                }),
            ),
            text_script("child step 1 complete"),
            text_script("parent saw fresh result"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;

    harness.prompt("spawn once").await;
    let children = child_sessions(&harness.store, &harness.session).await;
    assert_eq!(
        children.len(),
        1,
        "all-keys filler must NOT trigger accidental 2-way partitioning"
    );

    // Now simulate continuing an existing child with the exact Fireworks all-keys filler payload.
    let harness3 = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_cont_ok",
                json!({
                    "agent": "",
                    "description": "",
                    "prompt": "continue task",
                    "model": "",
                    "key": "",
                    "lane": "",
                    "group": "",
                    "sessionID": "ses_fw_child",
                    "role": "worker",
                    "background": false,
                    "force_new": false,
                    "partitions": 2,
                    "partition_index": 0,
                    "partition_count": 2,
                    "allow_peers": [""],
                    "capabilities": [""],
                    "spawn": {"allow": false, "attach": "child", "max_depth": 0},
                    "expectation": expectation()
                }),
            ),
            text_script("continued ok"),
            text_script("all done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let _ = create_child(&harness3, &harness3.session, "ses_fw_child", "general").await;

    harness3.prompt("continue child").await;
    let failures = harness3.sink.data("session.tool.failed");
    assert!(
        failures.is_empty(),
        "Fireworks all-keys filler on sessionID continuation must not fail: {failures:?}"
    );
    let successes = harness3.sink.data("session.tool.success");
    assert!(
        successes.iter().any(|s| s["id"] == "call_cont_ok"),
        "expected call_cont_ok success: {successes:?}"
    );
}

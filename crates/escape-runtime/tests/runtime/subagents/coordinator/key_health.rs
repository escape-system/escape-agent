//! Selectable `key_health` model visibility, curated lists, and coordinator model policy.

use std::sync::Arc;

use serde_json::{Value, json};

use super::helpers::{
    curated_test_config, enable_l4, seed_curated_catalog_and_creds, seed_google_oauth_without_hook,
    seed_selectable_catalog_and_creds,
};
use crate::support::*;

#[tokio::test]
async fn organizer_defaults_to_coordinator_resolves_configured_model_and_sees_key_health_models() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("parent done"),
            text_script("organizer complete"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": { "background_default": false },
            "models": { "chains": { "organizer": ["test/beta", "test/alpha"] } }
        }),
        None,
    )
    .await;
    enable_l4(&harness).await;
    harness
        .store
        .create_credential(escape_store::NewCredential {
            id: Some("cred_a".to_owned()),
            integration_id: "test".to_owned(),
            label: Some("Primary".to_owned()),
            value: json!({"type": "key", "key": "sk-secret-value"}),
            active: Some(true),
        })
        .await
        .expect("cred");

    harness.prompt("check resources").await;
    let requests = harness.model.requests();
    let kh_text = request_tool_result(&requests[1], 0);
    let kh_meta: Value = serde_json::from_str(&kh_text).expect("json key_health");
    assert_eq!(kh_meta["agentModels"]["organizer"], "test/beta");
    let models = kh_meta["providers"][0]["models"]
        .as_array()
        .expect("models array");
    assert!(models.iter().any(|m| m["ref"] == "test/beta"), "{models:?}");
    assert!(!kh_text.contains("sk-secret-value"));

    let spawn = subagent_tool(&harness, "subagent");
    let spawned = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "orchestrate wave",
                "prompt": "coordinate sub-tasks",
                "background": false,
            }),
        )
        .await
        .expect("spawn organizer");
    let meta = spawned.metadata.expect("meta");
    assert_eq!(meta["modelSource"], "chain");
    assert_eq!(meta["model"]["providerID"], "test");
    assert_eq!(meta["model"]["id"], "beta");
    let child_id = meta["sessionID"].as_str().expect("child id");
    let node = harness
        .store
        .session_node(child_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(node.agent, "organizer");
    assert_eq!(node.role, "coordinator");
    assert_eq!(node.parent_id, None);
    assert_eq!(node.depth, 0);
    assert_eq!(node.root_id, harness.session);
    assert_eq!(node.peer_id.as_deref(), Some(harness.session.as_str()));
}

#[tokio::test]
async fn key_health_filters_to_selectable_models_and_keeps_notes_and_favorites() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "agents": { "builder": { "model": "test/beta" } },
            "models": {
                "hidden": ["test/hidden-one"],
                "notes": { "test/beta": "use sparingly" }
            }
        }),
        None,
    )
    .await;
    seed_selectable_catalog_and_creds(&harness).await;

    harness.prompt("inspect").await;
    let requests = harness.model.requests();
    let raw = request_tool_result(&requests[1], 0);
    assert!(!raw.contains('\n'), "compact JSON expected: {raw}");
    let kh: Value = serde_json::from_str(&raw).expect("parse json");
    assert_eq!(kh["agentModels"]["foreman"], "test/beta");

    let providers = kh["providers"].as_array().expect("providers");
    let refs_of = |pid: &str| -> Vec<String> {
        providers
            .iter()
            .find(|p| p["providerID"] == pid)
            .expect("provider")["models"]
            .as_array()
            .expect("models")
            .iter()
            .filter_map(|m| m["ref"].as_str().map(str::to_owned))
            .collect()
    };
    assert_eq!(
        refs_of("google"),
        vec!["google/antigravity-gemini-4-hydrogen"]
    );
    assert_eq!(refs_of("test"), vec!["test/alpha", "test/beta"]);
    let test_models = providers
        .iter()
        .find(|p| p["providerID"] == "test")
        .unwrap()["models"]
        .as_array()
        .unwrap();
    assert_eq!(test_models[1]["note"], "use sparingly");
}

#[tokio::test]
async fn curated_lists_restrict_key_health_models() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        curated_test_config(),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;

    harness.prompt("inspect").await;
    let requests = harness.model.requests();
    let kh: Value = serde_json::from_str(&request_tool_result(&requests[1], 0)).expect("json");
    assert_eq!(kh["chain"], json!(["test/beta"]));
    assert_eq!(kh["favorites"], json!(["test/alpha"]));

    let providers = kh["providers"].as_array().expect("providers");
    let test_provider = providers
        .iter()
        .find(|p| p["providerID"] == "test")
        .expect("test provider");
    let test_refs: Vec<&str> = test_provider["models"]
        .as_array()
        .expect("test models")
        .iter()
        .filter_map(|m| m["ref"].as_str())
        .collect();
    assert_eq!(
        test_refs,
        vec!["test/alpha", "test/beta"],
        "unlisted test/unlisted must not leak when curated list exists"
    );
    let other_provider = providers
        .iter()
        .find(|p| p["providerID"] == "other")
        .expect("other provider key health still visible");
    assert!(
        other_provider.get("models").is_none(),
        "unlisted provider must have no models when curated list exists: {other_provider}"
    );
}

#[tokio::test]
async fn curated_lists_restrict_coordinator_spawns() {
    let harness = Harness::new(
        vec![
            text_script("coord done"),
            text_script("worker ok"),
            text_script("worker ok 2"),
            text_script("direct ok"),
        ],
        Arc::new(AllowAll),
        curated_test_config(),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;
    enable_l4(&harness).await;

    let spawn = subagent_tool(&harness, "subagent");
    let coord_out = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord",
                "prompt": "ok",
                "background": false
            }),
        )
        .await
        .expect("spawn coordinator");
    let coord_id = coord_out.metadata.unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let coord_ctx = tool_context(&harness, &coord_id);

    for forbidden in ["other/gamma", "other/noted-only", "test/unlisted"] {
        let err = spawn
            .execute(
                &coord_ctx,
                json!({
                    "agent": "general",
                    "description": "unlisted forbidden",
                    "prompt": "ok",
                    "model": forbidden,
                    "background": false
                }),
            )
            .await
            .expect_err("coordinator must reject unlisted model");
        assert!(
            err.to_string().contains("ModelPolicyError"),
            "{forbidden}: {err}"
        );
    }

    for allowed in ["test/alpha", "test/beta"] {
        spawn
            .execute(
                &coord_ctx,
                json!({
                    "agent": "general",
                    "description": "curated ok",
                    "prompt": "ok",
                    "model": allowed,
                    "background": false
                }),
            )
            .await
            .expect("curated model allowed");
    }

    // Direct non-coordinator calls keep full catalog access without restriction.
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "direct call ok",
                "prompt": "ok",
                "model": "other/gamma",
                "background": false
            }),
        )
        .await
        .expect("direct explicit model stays allowed");
}

#[tokio::test]
async fn key_health_and_spawn_reject_google_oauth_without_antigravity_hook_and_cooling_pool() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_google_oauth_without_hook(&harness).await;

    // Without an attached Antigravity hook, consumer Google OAuth must not appear
    // as a healthy direct provider or leak direct AI Studio models.
    harness.prompt("inspect").await;
    let requests = harness.model.requests();
    let kh: Value = serde_json::from_str(&request_tool_result(&requests[1], 0)).expect("json");
    let providers = kh["providers"].as_array().expect("providers");
    assert!(
        providers.iter().all(|p| p["providerID"] != "google"),
        "disabled consumer OAuth google row must stay absent: {kh}"
    );
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["providerID"], "test");

    // Spawning onto google/gemini-3.1-pro-preview must fail fast cleanly rather
    // than firing an unauthenticated 403 request.
    let spawn = subagent_tool(&harness, "subagent");
    let ctx = tool_context(&harness, &harness.session);
    let google_err = spawn
        .execute(
            &ctx,
            json!({
                "agent": "general",
                "description": "unusable google oauth",
                "prompt": "hi",
                "model": "google/gemini-3.1-pro-preview"
            }),
        )
        .await
        .expect_err("google oauth without hook must fail spawn");
    assert!(
        google_err.to_string().contains("NoUsableCredentialError"),
        "{google_err}"
    );

    // Cooling the single usable `test` credential must cause spawn to fail
    // with KeyCooldownError rather than firing an unauthenticated 401 turn.
    harness.runtime.key_pool().mark(
        "test",
        Some("cred_test"),
        escape_llm::FailureKind::RateLimit,
        escape_types::now_millis(),
    );
    let cooldown_err = spawn
        .execute(
            &ctx,
            json!({
                "agent": "general",
                "description": "all keys cooling",
                "prompt": "hi",
                "model": "test/alpha"
            }),
        )
        .await
        .expect_err("all-cooling provider must fail spawn");
    assert!(
        cooldown_err.to_string().contains("KeyCooldownError"),
        "{cooldown_err}"
    );
}

#[tokio::test]
async fn only_organizer_chain_keeps_unconstrained_models_visible_and_marks_allowed_agents() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
            text_script("general ok"),
        ],
        Arc::new(AllowAll),
        json!({
            "agents": {
                "architect": { "model": "test/alpha" },
                "review": { "model": "other/gamma" }
            },
            "models": {
                "restrict_coordinators": true,
                "chains": { "organizer": ["test/beta"] }
            }
        }),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;

    harness.prompt("inspect").await;
    let kh: Value =
        serde_json::from_str(&request_tool_result(&harness.model.requests()[1], 0)).expect("json");
    assert_eq!(kh["agentModels"]["architect"], "test/alpha");
    assert_eq!(kh["agentModels"]["review"], "other/gamma");

    let providers = kh["providers"].as_array().expect("providers");
    let find_model = |pid: &str, reference: &str| -> Value {
        providers
            .iter()
            .find(|p| p["providerID"] == pid)
            .expect("provider")["models"]
            .as_array()
            .expect("models")
            .iter()
            .find(|m| m["ref"] == reference)
            .cloned()
            .expect("model present")
    };
    let beta = find_model("test", "test/beta");
    assert!(
        beta.get("allowedAgents").is_none(),
        "model allowed for all 7 roles omits allowedAgents: {beta}"
    );
    let alpha = find_model("test", "test/alpha");
    assert_eq!(
        alpha["allowedAgents"],
        json!(["docs", "explore", "foreman", "general", "heavy", "ui"])
    );
    let gamma = find_model("other", "other/gamma");
    assert_eq!(
        gamma["allowedAgents"],
        json!(["docs", "explore", "foreman", "general", "heavy", "ui"])
    );

    subagent_tool(&harness, "subagent")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "unconstrained model ok",
                "prompt": "ok",
                "model": "other/gamma",
                "background": false
            }),
        )
        .await
        .expect("unconstrained general spawn stays allowed");
}

#[tokio::test]
async fn global_chain_with_foreman_override_marks_allowed_agents_and_scopes_union() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "models": {
                "restrict_coordinators": true,
                "chain": ["test/beta"],
                "chains": { "foreman": ["other/gamma"] }
            }
        }),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;

    harness.prompt("inspect").await;
    let kh: Value =
        serde_json::from_str(&request_tool_result(&harness.model.requests()[1], 0)).expect("json");
    let providers = kh["providers"].as_array().expect("providers");
    let test_models = providers
        .iter()
        .find(|p| p["providerID"] == "test")
        .expect("test")["models"]
        .as_array()
        .expect("test models");
    let test_refs: Vec<&str> = test_models
        .iter()
        .filter_map(|m| m["ref"].as_str())
        .collect();
    assert_eq!(
        test_refs,
        vec!["test/beta"],
        "unlisted test/unlisted stays hidden when every subagent role is curated"
    );
    assert_eq!(
        test_models[0]["allowedAgents"],
        json!(["docs", "explore", "general", "heavy", "organizer", "ui"])
    );

    let other_models = providers
        .iter()
        .find(|p| p["providerID"] == "other")
        .expect("other")["models"]
        .as_array()
        .expect("other models");
    assert_eq!(other_models.len(), 1);
    assert_eq!(other_models[0]["ref"], "other/gamma");
    assert_eq!(other_models[0]["allowedAgents"], json!(["foreman"]));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn quota_reserve_and_request_limits_match_spawn_denial_in_key_health() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "models": {
                "quota": {
                    "reserve_percent": 20,
                    "window_hours": 5,
                    "models": {
                        "test/alpha": { "max_cost_usd": 5.0 },
                        "test/beta": { "max_requests": 5 }
                    }
                }
            }
        }),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(escape_store::NewMessage {
            id: "msg_seed_alpha".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": { "providerID": "test", "id": "alpha" },
                "cost": 4.0,
                "tokens": { "input": 10, "output": 5, "reasoning": 0 },
            }),
            time_created: now,
        })
        .await
        .expect("seed alpha cost");
    for i in 0..4 {
        harness
            .store
            .append_message(escape_store::NewMessage {
                id: format!("msg_seed_beta_{i}"),
                session_id: harness.session.clone(),
                kind: "assistant".to_owned(),
                data: json!({
                    "model": { "providerID": "test", "id": "beta" },
                    "cost": 0.0,
                    "tokens": { "input": 1, "output": 1, "reasoning": 0 },
                }),
                time_created: now,
            })
            .await
            .expect("seed beta req");
    }

    harness.prompt("inspect").await;
    let kh: Value =
        serde_json::from_str(&request_tool_result(&harness.model.requests()[1], 0)).expect("json");
    let test_models = kh["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["providerID"] == "test")
        .expect("test")["models"]
        .as_array()
        .expect("models");
    let alpha = test_models
        .iter()
        .find(|m| m["ref"] == "test/alpha")
        .unwrap();
    assert_eq!(alpha["quota"]["remainingPercent"], json!(0.0));
    assert_eq!(alpha["quota"]["reservePercent"], json!(20));
    assert_eq!(alpha["quota"]["limited"], json!(true));
    assert!(alpha["quota"].get("remainingRequests").is_none());

    let beta = test_models
        .iter()
        .find(|m| m["ref"] == "test/beta")
        .unwrap();
    assert_eq!(beta["quota"]["remainingPercent"], json!(0.0));
    assert_eq!(beta["quota"]["remainingRequests"], json!(0));
    assert_eq!(beta["quota"]["reservePercent"], json!(20));
    assert_eq!(beta["quota"]["limited"], json!(true));

    let spawn = subagent_tool(&harness, "subagent");
    let ctx = tool_context(&harness, &harness.session);
    let alpha_err = spawn
        .execute(
            &ctx,
            json!({"agent": "general", "description": "over cost", "prompt": "hi", "model": "test/alpha"}),
        )
        .await
        .expect_err("alpha exhausted by reserve");
    assert!(
        alpha_err.to_string().contains("quota_cost 4.00/4.00"),
        "{alpha_err}"
    );
    let beta_err = spawn
        .execute(
            &ctx,
            json!({"agent": "general", "description": "over reqs", "prompt": "hi", "model": "test/beta"}),
        )
        .await
        .expect_err("beta exhausted by reserve");
    assert!(
        beta_err.to_string().contains("quota_requests 4/5"),
        "{beta_err}"
    );
}

#[tokio::test]
async fn provider_filter_keeps_global_agent_models_and_rotates_past_cooling_active_key() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "key_health",
                "call_kh",
                json!({"provider": "other", "include_models": true}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "agents": { "organizer": { "model": "test/beta" } },
            "models": { "chain": ["test/beta"] }
        }),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;
    harness
        .store
        .create_credential(escape_store::NewCredential {
            id: Some("cred_test_backup".to_owned()),
            integration_id: "test".to_owned(),
            label: Some("Backup".to_owned()),
            value: json!({"type": "key", "key": "sk-backup"}),
            active: Some(false),
        })
        .await
        .expect("backup cred");
    harness.runtime.key_pool().mark(
        "test",
        Some("cred_test"),
        escape_llm::FailureKind::RateLimit,
        escape_types::now_millis(),
    );

    harness.prompt("inspect other").await;
    let kh: Value =
        serde_json::from_str(&request_tool_result(&harness.model.requests()[1], 0)).expect("json");
    let providers = kh["providers"].as_array().expect("providers");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["providerID"], "other");
    assert_eq!(kh["agentModels"]["organizer"], "test/beta");
    assert_eq!(kh["chain"], json!(["test/beta"]));
    assert_eq!(
        kh["agentSelections"]["organizer"]["credentialID"], "cred_test_backup",
        "cooling active key must resolve display selection to healthy backup: {kh}"
    );
}

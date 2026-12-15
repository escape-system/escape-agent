//! Organizer coordinator model routing, selectable `key_health`, upper-session worker spawn, and `builder`.

use std::sync::Arc;
use std::time::Duration;

use oc_runtime::SubagentTools;
use serde_json::{Value, json};

use super::session_messages;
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
    harness
        .store
        .create_credential(oc_store::NewCredential {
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

#[derive(Debug)]
struct AgHook;

impl oc_llm::LlmTransportHook for AgHook {
    fn handles(&self, _request: &oc_llm::LlmRequest) -> bool {
        false
    }

    fn stream(&self, _request: oc_llm::LlmRequest) -> oc_llm::HookStreamFuture {
        unreachable!()
    }

    fn dynamic_models(&self) -> Vec<oc_llm::ModelInfo> {
        let snap = json!({
            "google": {
                "id": "google",
                "name": "Google",
                "env": ["GOOGLE_API_KEY"],
                "models": {
                    "antigravity-gemini-4-hydrogen": chat_entry("antigravity-gemini-4-hydrogen", "Gemini 4 Hydrogen (Antigravity)", None, true, 200_000)
                }
            }
        });
        oc_llm::Catalog::from_snapshot(&snap.to_string())
            .expect("ag snap")
            .models()
    }
}

fn chat_entry(id: &str, name: &str, status: Option<&str>, tools: bool, ctx: u64) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), json!(id));
    obj.insert("type".to_owned(), json!("chat"));
    obj.insert("name".to_owned(), json!(name));
    obj.insert("release_date".to_owned(), json!("2026-01-01"));
    obj.insert(
        "modalities".to_owned(),
        json!({"input": ["text"], "output": ["text"]}),
    );
    obj.insert(
        "capabilities".to_owned(),
        json!({"tools": {"supported": tools}, "temperature": true}),
    );
    obj.insert(
        "limit".to_owned(),
        json!({"context": ctx, "output": 16_000}),
    );
    obj.insert(
        "cost".to_owned(),
        json!({"text": {"input": {"price": 1}, "output": {"price": 2}}}),
    );
    obj.insert(
        "api".to_owned(),
        json!({"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}),
    );
    if let Some(st) = status {
        obj.insert("status".to_owned(), json!(st));
    }
    Value::Object(obj)
}

struct SingleGateModel {
    gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl oc_runtime::ModelClient for SingleGateModel {
    fn stream(
        &self,
        request: oc_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<oc_llm::LlmStream, oc_llm::LlmError>> {
        use futures_util::StreamExt;
        use futures_util::stream;
        use oc_llm::{LlmEvent, Usage};
        let is_worker = request.messages.iter().any(|msg| {
            msg.content.iter().any(|part| {
                part.as_text()
                    .is_some_and(|text| text.contains("check crate"))
            })
        });
        let gate = if is_worker {
            self.gate.lock().expect("gate").take()
        } else {
            None
        };
        Box::pin(async move {
            if let Some(rx) = gate {
                let _ = rx.await;
            }
            let text = "worker finished cleanly".to_owned();
            Ok(stream::iter(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: text.clone(),
                },
                LlmEvent::TextEnd { text },
                LlmEvent::Finish {
                    reason: "stop".to_owned(),
                    usage: Usage::default(),
                },
            ])
            .boxed())
        })
    }
}

async fn seed_selectable_catalog_and_creds(harness: &Harness) {
    let mut embed = chat_entry("embed", "Embed", None, false, 8_192);
    embed["type"] = json!("embedding");
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000),
                "beta": chat_entry("beta", "Beta", None, true, 100_000),
                "hidden-one": chat_entry("hidden-one", "Hidden One", None, true, 100_000),
                "deprecated-one": chat_entry("deprecated-one", "Deprecated", Some("deprecated"), true, 100_000),
                "no-tools": chat_entry("no-tools", "No Tools", None, false, 100_000),
                "embed": embed,
            }
        },
        "google": {
            "id": "google",
            "name": "Google",
            "env": ["GOOGLE_API_KEY"],
            "models": {
                "gemini-2.5-pro": chat_entry("gemini-2.5-pro", "Raw Gemini 2.5 Pro", None, true, 1_000_000)
            }
        }
    });
    harness.config.catalog.replace(
        oc_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    harness.config.client.set_hook(Some(Arc::new(AgHook)));
    for (id, int_id, val) in [
        (
            "cred_test",
            "test",
            json!({"type": "key", "key": "sk-test"}),
        ),
        (
            "cred_google_oauth",
            "google",
            json!({"type": "oauth", "access": "ya29.test"}),
        ),
    ] {
        harness
            .store
            .create_credential(oc_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: val,
                active: Some(true),
            })
            .await
            .expect("cred");
    }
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

async fn seed_curated_catalog_and_creds(harness: &Harness) {
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000),
                "beta": chat_entry("beta", "Beta", None, true, 100_000),
                "unlisted": chat_entry("unlisted", "Unlisted", None, true, 100_000),
            }
        },
        "other": {
            "id": "other",
            "name": "Other Provider",
            "env": ["OTHER_API_KEY"],
            "models": {
                "gamma": chat_entry("gamma", "Gamma", None, true, 100_000),
                "noted-only": chat_entry("noted-only", "Noted Only", None, true, 100_000),
            }
        }
    });
    harness.config.catalog.replace(
        oc_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    for (id, int_id) in [("cred_test", "test"), ("cred_other", "other")] {
        harness
            .store
            .create_credential(oc_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: json!({"type": "key", "key": "sk-test"}),
                active: Some(true),
            })
            .await
            .expect("cred");
    }
}

fn curated_test_config() -> Value {
    json!({
        "agents": {
            "general": { "model": "test/beta" },
            "organizer": { "model": "test/beta" }
        },
        "models": {
            "chain": ["test/beta"],
            "favorites": ["test/alpha"],
            "notes": {
                "test/beta": "primary curated",
                "other/noted-only": "note alone does not whitelist"
            }
        }
    })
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

async fn seed_google_oauth_without_hook(harness: &Harness) {
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000)
            }
        },
        "google": {
            "id": "google",
            "name": "Google",
            "env": ["GOOGLE_API_KEY"],
            "models": {
                "gemini-3.1-pro-preview": chat_entry("gemini-3.1-pro-preview", "Direct Gemini 3.1 Pro", None, true, 1_000_000)
            }
        }
    });
    harness.config.catalog.replace(
        oc_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    for (id, int_id, val) in [
        (
            "cred_test",
            "test",
            json!({"type": "key", "key": "sk-test"}),
        ),
        (
            "cred_google_oauth",
            "google",
            json!({"type": "oauth", "access": "ya29.consumer-oauth"}),
        ),
    ] {
        harness
            .store
            .create_credential(oc_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: val,
                active: Some(true),
            })
            .await
            .expect("cred");
    }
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
        oc_llm::FailureKind::RateLimit,
        oc_types::now_millis(),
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

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn organizer_attaches_workers_to_upper_session_and_routes_reporting() {
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({
            "subagents": {
                "background_default": true,
                "digest_model": "test/alpha"
            }
        }),
        None,
    )
    .await;
    // Switch root to /basic (`max_depth = 1`) to prove coordinator parent-attachment
    // works even when depth-2 nesting is prohibited.
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                metadata: Some(json!({"subagentMode": "basic"})),
                ..oc_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch basic mode");

    let model = Arc::new(SingleGateModel {
        gate: std::sync::Mutex::new(Some(gate_rx)),
    });
    let runtime = oc_runtime::Runtime::new_with_model_client(harness.config.clone(), model)
        .with_scribe(FakeScribe::new("checked cleanly"));
    let registry = SubagentTools::new(runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let roster = registry.get("roster").cloned().expect("roster");
    let digest = registry.get("digest").expect("digest");
    let talk = registry.get("talk").expect("talk");

    // 1. Root spawns persistent organizer coordinator.
    let org_res = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "team leader",
                "prompt": "lead workers",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_res.metadata.expect("org meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle");
    let org_node = harness
        .store
        .session_node(&org_id)
        .await
        .expect("org node")
        .expect("present");
    assert_eq!(org_node.parent_id, None, "organizer sits at root level");
    assert_eq!(org_node.depth, 0);
    assert_eq!(org_node.root_id, harness.session);
    assert_eq!(org_node.peer_id.as_deref(), Some(harness.session.as_str()));
    let org_info = harness
        .store
        .get_session(&org_id)
        .await
        .expect("org info")
        .expect("present");
    assert!(org_info.get("parentID").is_none());
    assert_eq!(org_info["metadata"]["peerID"], harness.session);

    let root_roster = roster
        .execute(&tool_context(&harness, &harness.session), json!({}))
        .await
        .expect("root roster");
    let root_children = root_roster.metadata.expect("root roster meta")["children"]
        .as_array()
        .expect("children")
        .clone();
    let org_entry = root_children
        .iter()
        .find(|entry| entry["id"] == org_id)
        .expect("root roster lists peer organizer");
    assert!(org_entry.get("parentID").is_none());
    assert_eq!(org_entry["peerID"], harness.session);
    assert_eq!(org_entry["depth"], 0);

    // 2. Organizer spawns a worker: automatically attaches onto the main session
    // (`depth = 1`) even under `/basic`, carrying `coordinatorID = org_id`.
    let worker_res = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "agent": "builder",
                "description": "run cargo check",
                "prompt": "check crate",
                "background": true,
            }),
        )
        .await
        .expect("organizer spawns builder onto parent session");
    let worker_id = worker_res.metadata.expect("worker meta")["sessionID"]
        .as_str()
        .expect("worker id")
        .to_owned();
    let worker_node = harness
        .store
        .session_node(&worker_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(
        worker_node.parent_id.as_deref(),
        Some(harness.session.as_str()),
        "worker sits directly under the upper root session"
    );
    assert_eq!(worker_node.depth, 1);
    let worker_info = harness
        .store
        .get_session(&worker_id)
        .await
        .expect("info")
        .expect("present");
    assert_eq!(worker_info["metadata"]["coordinatorID"], org_id);

    // Non-coordinator worker cannot attach siblings to its parent session or as peers.
    let worker_err = spawn
        .execute(
            &tool_context(&harness, &worker_id),
            json!({
                "agent": "explore",
                "description": "illegal",
                "prompt": "nope",
                "spawn": { "attach": "parent" }
            }),
        )
        .await
        .expect_err("non-coordinator cannot attach to parent");
    assert!(
        worker_err.to_string().contains("SpawnForbiddenError"),
        "{worker_err}"
    );
    let peer_err = spawn
        .execute(
            &tool_context(&harness, &worker_id),
            json!({
                "agent": "explore",
                "description": "illegal peer",
                "prompt": "nope",
                "spawn": { "attach": "peer" }
            }),
        )
        .await
        .expect_err("non-coordinator child cannot attach as peer");
    assert!(
        peer_err.to_string().contains("SpawnForbiddenError"),
        "{peer_err}"
    );

    // 3. Coordinated worker talks upward: omitted `to` routes to organizer, while
    // explicit `to = root` is rejected while coordinator is active.
    talk.execute(
        &tool_context(&harness, &worker_id),
        json!({"kind": "note", "text": "progress to leader"}),
    )
    .await
    .expect("default talk routes to coordinator");
    let org_inbox = harness.store.list_inbox(&org_id).await.expect("org inbox");
    let org_msgs_after_talk = session_messages(&harness.store, &org_id).await;
    assert!(
        org_inbox
            .iter()
            .any(|row| row.pointer("/payload/text").and_then(Value::as_str)
                == Some("progress to leader"))
            || org_msgs_after_talk.iter().any(|msg| {
                msg.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains("progress to leader"))
            }),
        "omitted `to` on coordinated worker delivered to organizer: inbox={org_inbox:?} msgs={org_msgs_after_talk:?}"
    );
    let direct_root_err = talk
        .execute(
            &tool_context(&harness, &worker_id),
            json!({"to": harness.session, "kind": "note", "text": "bypass leader"}),
        )
        .await
        .expect_err("coordinated worker cannot bypass active coordinator to root");
    assert!(
        direct_root_err.to_string().contains(&org_id),
        "error names coordinator: {direct_root_err}"
    );

    // Drain organizer inbox before testing `roster(wait_all=true)` across coordinated siblings.
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle after talk");
    let ctx_org = tool_context(&harness, &org_id);
    let wait_task = tokio::spawn(async move {
        roster
            .execute(&ctx_org, json!({"wait_seconds": 10, "wait_all": true}))
            .await
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !wait_task.is_finished(),
        "organizer roster must watch busy coordinated siblings on parent session"
    );
    let _ = gate_tx.send(());
    let roster_out = tokio::time::timeout(IDLE_WAIT, wait_task)
        .await
        .expect("roster finished")
        .expect("join")
        .expect("roster ok");
    let roster_meta = roster_out.metadata.expect("roster meta");
    assert_eq!(roster_meta["wakeReason"], "all_settled");
    assert_eq!(roster_meta["counts"]["total"], 1);
    assert_eq!(roster_meta["counts"]["completed"], 1);
    assert_eq!(roster_meta["siblings"][0]["coordinatorID"], org_id);

    // 4. Completion synthetic landed on organizer, NOT root.
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org settled");
    let org_msgs = session_messages(&harness.store, &org_id).await;
    assert!(
        org_msgs.iter().any(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(&worker_id)
        }),
        "organizer received completion report for sibling worker"
    );
    let root_msgs = session_messages(&harness.store, &harness.session).await;
    assert!(
        !root_msgs.iter().any(|m| {
            m.pointer("/metadata/childID").and_then(Value::as_str) == Some(&worker_id)
        }),
        "root session was NOT spammed with worker completion"
    );

    // 5. Organizer may summarize coordinated sibling via `digest`, report
    // back to its main peer via `talk` (omitted `to`), and root can `digest`
    // and continue the peer organizer across waves.
    let digest_res = digest
        .execute(
            &tool_context(&harness, &org_id),
            json!({"session_id": worker_id, "question": "status?"}),
        )
        .await
        .expect("coordinator can digest coordinated sibling");
    assert!(!digest_res.output.unwrap_or_default().is_empty());

    talk.execute(
        &tool_context(&harness, &org_id),
        json!({"kind": "note", "text": "synthesis ready"}),
    )
    .await
    .expect("peer organizer talks back to main session");
    let root_inbox = harness
        .store
        .list_inbox(&harness.session)
        .await
        .expect("root inbox");
    let root_msgs_after_talk = session_messages(&harness.store, &harness.session).await;
    assert!(
        root_inbox.iter().any(|row| {
            row.pointer("/payload/text").and_then(Value::as_str) == Some("synthesis ready")
        }) || root_msgs_after_talk.iter().any(|msg| {
            msg.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains("synthesis ready"))
        }),
        "organizer talk delivered to main session: inbox={root_inbox:?} msgs={root_msgs_after_talk:?}"
    );

    let root_digest_org = digest
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"session_id": org_id, "question": "what did organizer report?"}),
        )
        .await
        .expect("main session can digest peer organizer");
    assert!(!root_digest_org.output.unwrap_or_default().is_empty());

    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "sessionID": org_id,
                "description": "next wave",
                "prompt": "continue coordination",
                "background": true,
            }),
        )
        .await
        .expect("main session can continue peer organizer");
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle wave 2");

    // 6. Verify organizer & builder permission matrices through ConfigService.
    for action in ["shell", "bash", "edit", "write", "patch"] {
        assert_eq!(
            harness
                .config
                .config
                .evaluate(Some("organizer"), action, "*"),
            oc_config::Effect::Deny,
            "organizer must deny {action}"
        );
    }
    for action in ["read", "glob", "grep", "code_intel"] {
        assert_eq!(
            harness
                .config
                .config
                .evaluate(Some("organizer"), action, "*"),
            oc_config::Effect::Allow,
            "organizer keeps read-only {action}"
        );
    }
    for action in ["edit", "write", "patch", "question"] {
        assert_eq!(
            harness.config.config.evaluate(Some("builder"), action, "*"),
            oc_config::Effect::Deny,
            "builder->foreman must deny {action}"
        );
    }
    for action in ["shell", "job", "read", "subagent"] {
        assert_eq!(
            harness.config.config.evaluate(Some("builder"), action, "*"),
            oc_config::Effect::Allow,
            "builder->foreman must allow {action}"
        );
    }

    // 7. Deleting the main session cascades to its peer organizer too.
    harness
        .store
        .delete_session(&harness.session)
        .await
        .expect("delete root");
    assert!(
        harness
            .store
            .get_session(&org_id)
            .await
            .expect("get org")
            .is_none(),
        "deleting root deletes its peer organizer"
    );
}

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

#[tokio::test]
async fn organizer_denies_lane_queue_while_allowing_lane_status() {
    #[derive(Debug)]
    struct DummyEvents;
    impl oc_jobs::JobEvents for DummyEvents {
        fn changed(&self, _job: &oc_jobs::Job) {}
    }
    #[derive(Debug)]
    struct DummyRunner;
    impl oc_jobs::JobRunner for DummyRunner {
        fn run<'a>(
            &'a self,
            _job: &'a oc_jobs::Job,
        ) -> oc_jobs::BoxFuture<'a, oc_jobs::RunnerResult> {
            Box::pin(async { oc_jobs::RunnerResult::success() })
        }
    }

    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_spawn_org",
                json!({
                    "agent": "organizer",
                    "description": "coord",
                    "prompt": "test job permission",
                    "background": false,
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "job",
                "call_org_queue",
                json!({
                    "action": "queue",
                    "command": "echo bypass",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "job",
                "call_org_status",
                json!({
                    "action": "status",
                    "expectation": expectation(),
                }),
            ),
            text_script("organizer finished"),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let jobs = Arc::new(oc_jobs::JobService::new(
        oc_jobs::JobConfig::default(),
        Arc::new(DummyRunner),
        Arc::new(DummyEvents),
        Arc::new(oc_jobs::SystemClock),
    ));
    let runtime = harness.restart().with_jobs(jobs);
    runtime.start().await.expect("start");
    harness.enqueue("spawn organizer").await;
    runtime.notify(&harness.session).await.expect("notify root");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(
        failures.len(),
        1,
        "only lane(queue) must be denied for organizer: {failures:?}"
    );
    assert_eq!(failures[0]["id"], "call_org_queue");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    assert_eq!(failures[0]["executed"], false);

    let successes = harness.sink.data("session.tool.success");
    assert!(
        successes.iter().any(|s| s["id"] == "call_org_status"),
        "organizer retains lane(status): {successes:?}"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn coordinator_spawns_distribute_healthy_keys_and_continue_rotates_model_and_key() {
    use std::collections::HashSet;

    let harness = Harness::new(
        vec![
            text_script("organizer initialized"),
            text_script("worker 1 first turn"),
            text_script("worker 2 first turn"),
            text_script("worker 1 rotated to beta on cred_test_2"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": { "background_default": false, "max_children": 4 },
            "agents": {
                "organizer": { "model": "test/alpha" }
            },
            "models": {
                "chain": ["test/beta", "test/alpha"]
            }
        }),
        None,
    )
    .await;
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000),
                "beta": chat_entry("beta", "Beta", None, true, 100_000),
                "unlisted": chat_entry("unlisted", "Unlisted", None, true, 100_000),
            }
        }
    });
    harness.config.catalog.replace(
        oc_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    for (id, secret, active) in [
        ("cred_test_1", "sk-coord-1", true),
        ("cred_test_2", "sk-coord-2", false),
    ] {
        harness
            .store
            .create_credential(oc_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: "test".to_owned(),
                label: Some(id.to_owned()),
                value: json!({"type": "key", "key": secret}),
                active: Some(active),
            })
            .await
            .expect("cred");
    }
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_test_1"
                })),
                ..oc_store::SessionPatch::default()
            },
        )
        .await
        .expect("pin root session model+key");

    let registry = SubagentTools::new(harness.runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let org_out = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "role": "coordinator",
                "description": "spawn organizer",
                "prompt": "initialize coordinator",
                "background": false,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_out.metadata.expect("org meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    // Coordinator spawns two workers omitting `key`: must distribute across both
    // healthy keys rather than inheriting the coordinator/parent's single pinned key.
    let w1_out = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "description": "worker one",
                "prompt": "task 1",
                "background": false,
            }),
        )
        .await
        .expect("spawn worker 1");
    let w1_id = w1_out.metadata.expect("w1 meta")["sessionID"]
        .as_str()
        .expect("w1 id")
        .to_owned();

    let _w2_out = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "description": "worker two",
                "prompt": "task 2",
                "background": false,
            }),
        )
        .await
        .expect("spawn worker 2");

    let initial_worker_keys: HashSet<String> = harness.model.requests()[1..=2]
        .iter()
        .filter_map(|req| req.options.api_key.clone())
        .collect();
    assert_eq!(
        initial_worker_keys,
        HashSet::from(["sk-coord-1".to_owned(), "sk-coord-2".to_owned()]),
        "coordinator spawns must distribute healthy keys instead of pinning one parent key"
    );

    // Unlisted model rotation via `sessionID` continuation must still obey coordinator allowlist.
    let err = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "sessionID": w1_id,
                "description": "disallowed model rotation",
                "model": "test/unlisted",
                "prompt": "should be rejected",
                "background": false,
            }),
        )
        .await
        .expect_err("unlisted model on continue_child must be blocked");
    assert!(err.message.contains("ModelPolicyError"), "{}", err.message);

    // Valid rotation via `sessionID`: switches model, credential, agent, lane, and group cleanly.
    let rotated = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "sessionID": w1_id,
                "description": "rotate worker 1",
                "model": "test/beta",
                "key": "cred_test_2",
                "agent": "explore",
                "lane": "cargo",
                "group": "rot-wave",
                "prompt": "continue with rotated model and key",
                "background": false,
            }),
        )
        .await
        .expect("continue_child rotation succeeds");
    assert!(
        rotated
            .output
            .as_deref()
            .unwrap_or_default()
            .contains("beta")
    );

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[3].model.model.model_id, "beta");
    assert_eq!(requests[3].options.api_key.as_deref(), Some("sk-coord-2"));

    let row = harness
        .store
        .get_session(&w1_id)
        .await
        .expect("get worker 1")
        .expect("worker 1 exists");
    assert_eq!(row["agent"], "explore");
    assert_eq!(row["model"]["id"], "beta");
    assert_eq!(row["model"]["credentialID"], "cred_test_2");
    assert_eq!(row["metadata"]["lane"], "cargo");
    assert_eq!(row["metadata"]["group"], "rot-wave");
    assert_eq!(row["metadata"]["coordinatorID"], org_id);
}

#[tokio::test]
async fn parent_interrupt_also_interrupts_peer_coordinator_session() {
    use futures_util::StreamExt;
    use futures_util::stream;
    use oc_llm::LlmEvent;
    use std::sync::Mutex;

    struct BlockingCoordinatorModel {
        started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl oc_runtime::ModelClient for BlockingCoordinatorModel {
        fn stream(
            &self,
            _request: oc_llm::LlmRequest,
        ) -> futures_util::future::BoxFuture<'static, Result<oc_llm::LlmStream, oc_llm::LlmError>>
        {
            let tx = self.started.lock().expect("started").take();
            Box::pin(async move {
                if let Some(tx) = tx {
                    let _ = tx.send(());
                }
                let s = stream::once(async { LlmEvent::StepStart })
                    .chain(stream::pending())
                    .boxed();
                Ok(s)
            })
        }
    }

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let model = Arc::new(BlockingCoordinatorModel {
        started: Mutex::new(Some(started_tx)),
    });
    let runtime = oc_runtime::Runtime::new_with_model_client(harness.config.clone(), model);
    runtime.start().await.expect("start");

    let registry = SubagentTools::new(runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let out = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "role": "coordinator",
                "description": "peer coordinator",
                "prompt": "stay running until parent interrupted",
                "background": true,
            }),
        )
        .await
        .expect("spawn peer organizer");
    let org_id = out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    tokio::time::timeout(Duration::from_secs(5), started_rx)
        .await
        .expect("coordinator started streaming")
        .expect("oneshot ok");

    runtime
        .interrupt_with_reason(&harness.session, oc_types::InterruptReason::User)
        .await
        .expect("interrupt root");
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("peer coordinator settled after parent interrupt");
}

#[tokio::test]
async fn talk_to_coordinator_wakes_caller_when_coordinator_stops_without_talk() {
    let harness = Harness::new(
        vec![
            text_script("wave 1 done"),
            text_script("root saw wave 1"),
            text_script("wave 2 synthesis"),
            text_script("root resumed after wave 2"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");

    let spawned = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord wave 1",
                "prompt": "run wave 1",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = spawned.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after wave 1");

    // Wave 2 triggered via `talk` instead of `subagent(sessionID=...)`: when
    // organizer finishes with final text and never calls `talk` back, the
    // talk-reply watcher must still deliver the synthesis and wake root.
    talk.execute(
        &tool_context(&harness, &harness.session),
        json!({
            "to": org_id,
            "kind": "question",
            "text": "run wave 2",
        }),
    )
    .await
    .expect("talk wave 2 to organizer");

    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after wave 2 delivery");

    let root_msgs = session_messages(&harness.store, &harness.session).await;
    let wave2_deliveries: Vec<&Value> = root_msgs
        .iter()
        .filter(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/source").and_then(Value::as_str) == Some("subagent")
                && m.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains("wave 2 synthesis"))
        })
        .collect();
    assert_eq!(
        wave2_deliveries.len(),
        1,
        "expected watcher to deliver wave 2 synthesis once: {root_msgs:?}"
    );
}

#[tokio::test]
async fn talk_to_coordinator_does_not_double_deliver_when_coordinator_talks_back() {
    let harness = Harness::new(
        vec![
            text_script("wave 1 done"),
            text_script("root saw wave 1"),
            named_tool_script(
                "talk",
                "call_org_reply",
                json!({"kind": "answer", "text": "explicit wave 2 reply"}),
            ),
            text_script("wave 2 silent tail"),
            text_script("root saw explicit reply"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");

    let spawned = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord wave 1",
                "prompt": "run wave 1",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = spawned.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after wave 1");

    talk.execute(
        &tool_context(&harness, &harness.session),
        json!({
            "to": org_id,
            "kind": "question",
            "text": "run wave 2",
        }),
    )
    .await
    .expect("talk wave 2 to organizer");

    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after explicit reply");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let root_msgs = session_messages(&harness.store, &harness.session).await;
    assert!(
        root_msgs.iter().any(|m| {
            m.pointer("/metadata/source").and_then(Value::as_str) == Some("peer")
                && m.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t == "explicit wave 2 reply")
        }),
        "expected explicit talk reply on root: {root_msgs:?}"
    );
    let subagent_deliveries = root_msgs
        .iter()
        .filter(|m| m.pointer("/metadata/source").and_then(Value::as_str) == Some("subagent"))
        .count();
    assert_eq!(
        subagent_deliveries, 1,
        "watcher must skip duplicate wave 2 envelope when organizer already replied via talk: {root_msgs:?}"
    );
}

#[tokio::test]
async fn subagent_accepts_omitted_description_with_fallback() {
    let harness = Harness::new(
        vec![
            text_script("first ok"),
            text_script("root ok 1"),
            text_script("continued ok"),
            text_script("root ok 2"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");

    let created = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "prompt": "Inspect codebase structure cleanly",
                "background": true,
            }),
        )
        .await
        .expect("subagent without description succeeds");
    let org_id = created.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after first wave");

    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "sessionID": org_id,
                "prompt": "Second verification pass",
                "background": true,
            }),
        )
        .await
        .expect("subagent continuation without description succeeds");
    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after second wave");
}

#[tokio::test]
async fn talk_defaults_omitted_kind_and_accepts_message_alias() {
    let harness = Harness::new(
        vec![
            text_script("first ok"),
            text_script("root ok 1"),
            text_script("note 1 ack"),
            text_script("root note 1 ack"),
            text_script("note 2 ack"),
            text_script("root note 2 ack"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");

    let created = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord",
                "prompt": "Start coordinator",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = created.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let note1 = talk
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "to": org_id,
                "message": "ping without kind or text key",
            }),
        )
        .await
        .expect("talk defaults omitted kind and accepts message alias");
    assert_eq!(
        note1.output.as_deref(),
        Some(format!("note delivered to {org_id}").as_str())
    );
    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after note 1");

    let note2 = talk
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "to": org_id,
                "kind": "message",
                "text": "kind=message alias",
            }),
        )
        .await
        .expect("talk normalizes kind=message to note");
    assert_eq!(
        note2.output.as_deref(),
        Some(format!("note delivered to {org_id}").as_str())
    );
    harness
        .wait_for_events("session.execution.succeeded", 6)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after note 2");
}

#[tokio::test]
async fn depth_zero_peer_organizer_does_not_receive_project_boxes() {
    let harness = Harness::new(
        vec![
            text_script("organizer peer turn ok"),
            text_script("root received peer result"),
        ],
        Arc::new(AllowAll),
        json!({
            "project_boxes": { "enabled": true },
            "subagents": { "background_default": true }
        }),
        None,
    )
    .await;
    let project_id = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("root session")
        .and_then(|s| s["projectID"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "prj_runtime_test".to_owned());
    harness
        .store
        .write_box_scoped(
            oc_store::WriteBox {
                project_id: Some(project_id),
                scope: Some("project".to_owned()),
                key: "architecture-note".to_owned(),
                description: Some("Shared invariant".to_owned()),
                content: "important".to_owned(),
                ..oc_store::WriteBox::default()
            },
            false,
        )
        .await
        .expect("seed project box");

    let spawn = subagent_tool(&harness, "subagent");
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "peer organizer check",
                "prompt": "Report status",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let reqs = harness.model.requests();
    assert!(!reqs.is_empty());
    let org_system = reqs[0].system.join("\n");
    assert!(
        !org_system.contains("architecture-note"),
        "peer organizer must not receive root oc/project-boxes: {org_system}"
    );
}

struct CoordinatorAcpHarness {
    tools: Arc<std::sync::OnceLock<(oc_runtime::Runtime, std::path::PathBuf)>>,
    organizer_turns: std::sync::atomic::AtomicUsize,
    prompts: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl oc_runtime::HarnessTurnHook for CoordinatorAcpHarness {
    fn handles(&self, model: &oc_types::ModelRef) -> bool {
        model.provider_id == "antigravity-acp"
    }

    fn resolve_model(
        &self,
        catalog: &oc_llm::Catalog,
        _reference: &str,
    ) -> Option<oc_llm::ResolvedModel> {
        let client = oc_llm::SharedLlmClient::new(oc_llm::LlmClient::new().expect("llm client"));
        let mut resolved = client.resolve_model(catalog, "test/alpha").ok()?;
        "antigravity-acp".clone_into(&mut resolved.model.provider_id);
        "gemini-2.5-pro".clone_into(&mut resolved.model.id);
        "antigravity-acp".clone_into(&mut resolved.provider.id);
        Some(resolved)
    }

    async fn run_turn(
        &self,
        request: oc_runtime::HarnessTurnRequest,
        _cancel: oc_runtime::HarnessCancelToken,
        events: tokio::sync::mpsc::UnboundedSender<oc_runtime::HarnessStreamEvent>,
    ) -> oc_runtime::HarnessTurnOutcome {
        self.prompts
            .lock()
            .expect("prompts")
            .push((request.agent_id.clone(), request.prompt_text.clone()));

        let text = if request.agent_id == "organizer" {
            let turn = self
                .organizer_turns
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if turn == 0 {
                let (runtime, workdir) = self.tools.get().expect("runtime set").clone();
                let spawn = SubagentTools::new(runtime)
                    .registry()
                    .get("subagent")
                    .cloned()
                    .expect("subagent tool");
                let ctx = oc_tools::ToolContext {
                    session_id: request.session_id.clone(),
                    directory: workdir.clone(),
                    cwd: workdir,
                    cancel: None,
                    whole_read: false,
                };
                spawn
                    .execute(
                        &ctx,
                        json!({
                            "agent": "general",
                            "description": "acp worker task",
                            "prompt": "Produce marker FACT_991",
                            "background": true,
                            "expectation": expectation(),
                        }),
                    )
                    .await
                    .expect("organizer spawns worker");
                "Turn 1 dispatched worker; awaiting peer synthesis.".to_owned()
            } else {
                format!("Synthesis complete: {}", request.prompt_text)
            }
        } else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            "Worker result marker: FACT_991".to_owned()
        };

        let _ = events.send(oc_runtime::HarnessStreamEvent::TextDelta(text));
        let _ = events.send(oc_runtime::HarnessStreamEvent::TextEnd(String::new()));
        oc_runtime::HarnessTurnOutcome {
            acp_session_id: Some(format!("acp_{}", request.session_id)),
            interrupted: false,
            finish: oc_types::message::FinishReason::Stop,
            raw_finish: None,
            error: None,
            input_tokens: 100,
            output_tokens: 40,
            reasoning_tokens: 0,
            cache_read_tokens: 0,
            cost: 0.0,
        }
    }
}

#[tokio::test]
async fn acp_coordinator_waits_for_worker_and_turn_two_synthesis_before_completing() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_org_acp",
                json!({
                    "agent": "organizer",
                    "description": "coordinate acp workers",
                    "prompt": "Delegate and synthesize FACT_991",
                    "background": false,
                    "expectation": expectation(),
                }),
            ),
            text_script("root finished with synthesized answer"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": {
                "default_model": "antigravity-acp/gemini-2.5-pro",
                "agents": {
                    "organizer": { "model": "antigravity-acp/gemini-2.5-pro" }
                }
            }
        }),
        None,
    )
    .await;

    let runtime_cell = Arc::new(std::sync::OnceLock::new());
    let _ = runtime_cell.set((harness.runtime.clone(), harness.work.clone()));
    let hook = Arc::new(CoordinatorAcpHarness {
        tools: Arc::clone(&runtime_cell),
        organizer_turns: std::sync::atomic::AtomicUsize::new(0),
        prompts: std::sync::Mutex::new(Vec::new()),
    });
    harness
        .runtime
        .set_harness_turn_hook(Arc::clone(&hook) as _);

    harness.prompt("Run organizer coordination").await;

    let reqs = harness.model.requests();
    let seen_prompts = hook.prompts.lock().expect("prompts").clone();
    assert_eq!(
        reqs.len(),
        2,
        "root should make spawn call then final step; seen_prompts={seen_prompts:?}"
    );
    let org_result = reqs[1]
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|p| match p {
            oc_llm::ContentPart::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("subagent tool result to root");
    assert!(
        org_result.contains("Synthesis complete:") && org_result.contains("FACT_991"),
        "wait_child must hold across Turn-1 organizer yield until Turn-2 synthesis delivers FACT_991: {org_result}\nseen_prompts={seen_prompts:?}"
    );
}

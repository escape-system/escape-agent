use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use escape_llm::{LlmClient, SharedLlmClient};
use escape_server::router;
use escape_store::{NewCredential, NewMessage};
use escape_types::now_millis;
use serde_json::json;

use crate::harness::{HarnessParts, harness_parts, state_from};
use crate::support::{assert_no_nulls, call, find_provider};

/// A model client that is never called: these tests only read the
/// runtime-owned key-rotation table, never stream.
#[derive(Debug)]
pub(crate) struct NoopModel;

impl escape_runtime::ModelClient for NoopModel {
    fn stream(
        &self,
        _request: escape_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<escape_llm::LlmStream, escape_llm::LlmError>>
    {
        Box::pin(async {
            Ok(futures_util::StreamExt::boxed(
                futures_util::stream::empty::<escape_llm::LlmEvent>(),
            ))
        })
    }
}

/// Attach a runtime so `AppState::key_pool()` has an owner, returning the router
/// and the pool the test marks.
pub(crate) fn state_with_key_pool(parts: &HarnessParts) -> (Router, Arc<escape_llm::KeyPool>) {
    let state = state_from(parts);
    let config = Arc::clone(&parts.config);
    let catalog = state.catalog().expect("catalog");
    let store = Arc::clone(state.store().expect("store"));
    let broker = Arc::new(escape_server::PermissionBroker::from_state(&state));
    let sink = Arc::new(escape_server::BusSink::from_state(&state));
    let runtime = Arc::new(escape_runtime::Runtime::new_with_model_client(
        escape_runtime::RuntimeConfig {
            store,
            config,
            catalog: Arc::new(escape_llm::CatalogCell::from_arc(catalog)),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
            tools: Arc::new(escape_tools::ToolRegistry::with_defaults()),
            sink,
            permissions: broker.clone(),
        },
        Arc::new(NoopModel),
    ));
    let pool = Arc::clone(runtime.key_pool());
    let state = state.with_runtime(runtime).with_permissions(broker);
    (router(state), pool)
}

/// Per-provider `keys`: stored credentials in rotation order joined with the
/// runtime's key cooldowns. A provider with no credential row omits `keys`, and
/// a cooled key reports its deadline without hiding the model or the provider.
#[tokio::test]
async fn quotas_expose_per_provider_keys_and_key_cooldowns() {
    let parts = harness_parts().await;
    // A second `deepseek` key: `create_credential` deactivates its siblings, so
    // re-activate the first one to get exactly one active row out of two.
    parts
        .store
        .create_credential(NewCredential {
            id: Some("cred_deepseek_backup".to_owned()),
            integration_id: "deepseek".to_owned(),
            label: Some("DeepSeek Backup".to_owned()),
            value: json!({ "type": "key", "key": "sk-ds-backup-789" }),
            active: Some(false),
        })
        .await
        .unwrap();
    let (app, pool) = state_with_key_pool(&parts);

    let (status, body) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    assert_no_nulls(&body, "$");

    let deepseek = find_provider(&body, "deepseek");
    let keys = deepseek["keys"].as_array().expect("deepseek keys");
    assert_eq!(keys.len(), 2, "{deepseek}");
    assert_eq!(
        keys.iter().filter(|k| k["active"] == true).count(),
        1,
        "exactly one credential is the stored selection: {deepseek}"
    );
    assert_eq!(keys[0]["active"], true, "active key sorts first: {keys:?}");
    let labels: Vec<&str> = keys.iter().filter_map(|k| k["label"].as_str()).collect();
    assert!(labels.contains(&"DeepSeek API Key"), "{labels:?}");
    assert!(labels.contains(&"DeepSeek Backup"), "{labels:?}");
    // No per-key usage attribution exists; it must be zero, never invented.
    assert_eq!(keys[0]["usedCostUsd"], 0.0, "{deepseek}");
    assert_eq!(keys[0]["usedRequests"], 0, "{deepseek}");
    assert!(
        keys[0].get("cooldownUntilMs").is_none(),
        "a healthy key omits the cooldown: {keys:?}"
    );

    // A provider backed only by config/env owns no credential row: no `keys`.
    let envonly = find_provider(&body, "envonly");
    assert!(
        envonly.get("keys").is_none(),
        "`keys` is omitted without credentials: {envonly}"
    );

    // Cool one deepseek key: it reports the deadline and the failure class, and
    // the sibling key plus an unrelated provider stay untouched.
    let now = now_millis();
    pool.mark(
        "deepseek",
        Some("cred_deepseek_backup"),
        escape_llm::FailureKind::Quota,
        now,
    );
    let (status, body) = call(&app, Method::GET, "/api/quotas", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    let deepseek = find_provider(&body, "deepseek");
    let keys = deepseek["keys"].as_array().expect("deepseek keys");
    let cooling = keys
        .iter()
        .find(|k| k["credentialID"] == "cred_deepseek_backup")
        .expect("the marked key is listed");
    assert_eq!(cooling["limited"], true, "{cooling}");
    assert_eq!(cooling["kind"], "quota", "{cooling}");
    assert_eq!(cooling["failures"], 1, "{cooling}");
    assert!(
        cooling["cooldownUntilMs"]
            .as_i64()
            .is_some_and(|until| until > now),
        "the cooldown must be a future epoch ms: {cooling}"
    );
    let healthy = keys
        .iter()
        .find(|k| k["credentialID"] == "cred_deepseek")
        .expect("the other key is listed");
    assert_eq!(healthy["limited"], false, "{healthy}");
    assert!(healthy.get("cooldownUntilMs").is_none(), "{healthy}");
    // The provider itself is still connected and fully usable.
    assert_eq!(deepseek["connected"], true, "{deepseek}");
    for other in ["openrouter", "opencode-go"] {
        let entry = find_provider(&body, other);
        for key in entry["keys"].as_array().into_iter().flatten() {
            assert_eq!(key["limited"], false, "{other} must be unaffected: {key}");
        }
    }
}

pub(crate) async fn seed_attributed_go_keys(parts: &HarnessParts) {
    parts
        .store
        .create_credential(NewCredential {
            id: Some("cred_go".to_owned()),
            integration_id: "opencode-go".to_owned(),
            label: Some("OpenCode Go".to_owned()),
            value: json!({ "type": "key", "key": "oc-go-test-key" }),
            active: Some(true),
        })
        .await
        .unwrap();
    parts
        .store
        .create_credential(NewCredential {
            id: Some("cred_go_2".to_owned()),
            integration_id: "opencode-go".to_owned(),
            label: Some("OpenCode Go".to_owned()),
            value: json!({ "type": "key", "key": "oc-go-test-key-2" }),
            active: Some(false),
        })
        .await
        .unwrap();
    parts
        .store
        .create_credential(NewCredential {
            id: Some("cred_go_bad".to_owned()),
            integration_id: "opencode-go".to_owned(),
            label: Some("OpenCode Go".to_owned()),
            value: json!({ "type": "key", "key": "oc-go-invalid" }),
            active: Some(false),
        })
        .await
        .unwrap();

    let now = now_millis();
    for (idx, (cred_id, cost)) in [
        (Some("cred_go"), 1.25),
        (Some("cred_go_2"), 0.35),
        (None, 0.50),
    ]
    .into_iter()
    .enumerate()
    {
        let mut model = json!({ "providerID": "opencode-go", "id": "glm-5" });
        if let Some(cid) = cred_id {
            model["credentialID"] = json!(cid);
        }
        let created = now - 60_000 + i64::try_from(idx).unwrap() * 1_000;
        parts
            .store
            .append_message(NewMessage {
                id: format!("msg_go_attr_{idx}"),
                session_id: "ses_quota_history".to_owned(),
                kind: "assistant".to_owned(),
                data: json!({
                    "model": model,
                    "tokens": { "input": 100, "output": 50, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                    "cost": cost,
                    "time": { "created": created }
                }),
                time_created: created,
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn quotas_probe_multiple_credentials_and_attribute_key_usage() {
    let parts = harness_parts().await;
    seed_attributed_go_keys(&parts).await;

    let app = router(state_from(&parts));
    let (status, body) = call(&app, Method::POST, "/api/quotas/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    assert_no_nulls(&body, "$");

    let go = find_provider(&body, "opencode-go");
    assert_eq!(go["status"], "ok", "{go}");
    assert_eq!(go["windows"][1]["id"], "weekly");
    assert_eq!(go["windows"][1]["usedPercent"], 79.0);

    let keys = go["keys"].as_array().expect("opencode-go keys");
    assert_eq!(keys.len(), 3, "{go}");
    assert_eq!(keys[0]["credentialID"], "cred_go");
    assert_eq!(keys[0]["active"], true);
    assert_eq!(keys[0]["status"], "ok");
    assert_eq!(keys[0]["usedRequests"], 1);
    assert!((keys[0]["usedCostUsd"].as_f64().unwrap() - 1.25).abs() < 1e-6);
    assert_eq!(keys[0]["windows"][1]["usedPercent"], 79.0);
    assert_eq!(keys[0]["windows"][1]["remainingPercent"], 21.0);

    let k2 = keys
        .iter()
        .find(|k| k["credentialID"] == "cred_go_2")
        .expect("cred_go_2 present");
    assert_eq!(k2["active"], false);
    assert_eq!(k2["status"], "ok", "{k2}");
    assert_eq!(k2["usedRequests"], 1);
    assert!((k2["usedCostUsd"].as_f64().unwrap() - 0.35).abs() < 1e-6);
    assert_eq!(k2["windows"][0]["usedPercent"], 35.0);
    assert_eq!(k2["windows"][0]["remainingPercent"], 65.0);
    assert_eq!(k2["windows"][1]["usedPercent"], 12.0);
    assert_eq!(k2["windows"][1]["remainingPercent"], 88.0);
    assert_eq!(k2["windows"][2]["usedPercent"], 8.0);
    assert_eq!(k2["windows"][2]["remainingPercent"], 92.0);

    let bad = keys
        .iter()
        .find(|k| k["credentialID"] == "cred_go_bad")
        .expect("cred_go_bad present");
    assert_eq!(bad["status"], "error", "{bad}");
    assert!(
        bad["error"].as_str().is_some_and(|s| !s.is_empty()),
        "{bad}"
    );
    assert_eq!(bad["usedRequests"], 0);
    assert_eq!(bad["usedCostUsd"], 0.0);

    // Activating cred_go_2 via the HTTP control plane invalidates the cache
    // and promotes cred_go_2 to keys[0] + provider primary windows.
    let (status, _) = call(
        &app,
        Method::POST,
        "/api/credential/cred_go_2/activate",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, after) = call(&app, Method::GET, "/api/quotas?refresh=true", None).await;
    assert_eq!(status, StatusCode::OK, "{after:?}");
    let after = after.unwrap();
    let go_after = find_provider(&after, "opencode-go");
    assert_eq!(go_after["keys"][0]["credentialID"], "cred_go_2");
    assert_eq!(go_after["windows"][1]["usedPercent"], 12.0);
}

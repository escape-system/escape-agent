use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_server::AppState;
use serde_json::json;

use crate::support::{harness, row, send};

/// A runtime whose model layer is never called: the test only marks and
/// clears entries on the runtime-owned [`escape_llm::ModelHealth`] table.
#[derive(Debug)]
struct HealthOnlyModel;

impl escape_runtime::ModelClient for HealthOnlyModel {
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

/// Attach a runtime so `AppState::model_health()` / `key_pool()` have an owner,
/// and return the resulting router plus the shared health and key tables.
fn attach_runtime(
    state: &AppState,
) -> (
    axum::Router,
    Arc<escape_llm::ModelHealth>,
    Arc<escape_llm::KeyPool>,
) {
    let config = Arc::clone(state.config().expect("config"));
    let catalog = state.catalog().expect("catalog");
    let store = Arc::clone(state.store().expect("store"));
    let broker = Arc::new(escape_server::PermissionBroker::from_state(state));
    let sink = Arc::new(escape_server::BusSink::from_state(state));
    let runtime = Arc::new(escape_runtime::Runtime::new_with_model_client(
        escape_runtime::RuntimeConfig {
            store,
            config,
            catalog: Arc::new(escape_llm::CatalogCell::from_arc(catalog)),
            client: Arc::new(escape_llm::SharedLlmClient::new(
                escape_llm::LlmClient::new().expect("client"),
            )),
            tools: Arc::new(escape_tools::ToolRegistry::with_defaults()),
            sink,
            permissions: broker.clone(),
        },
        Arc::new(HealthOnlyModel),
    ));
    let health = Arc::clone(runtime.model_health());
    let pool = Arc::clone(runtime.key_pool());
    let state = state.clone().with_runtime(runtime).with_permissions(broker);
    (escape_server::router(state), health, pool)
}

#[tokio::test]
async fn registry_reports_runtime_model_health_and_drops_it_when_cleared() {
    let harness = harness(json!({}), None).await;
    let (app, health, _pool) = attach_runtime(&harness.state);

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        row(&body, "alpha").get("unavailable").is_none(),
        "a healthy model omits `unavailable`: {body}"
    );
    assert!(
        body["data"].get("modelHealth").is_none(),
        "an empty health table omits `modelHealth` (never null): {body}"
    );

    health.mark(
        "test/alpha",
        escape_llm::FailureKind::ModelUnavailable,
        escape_types::now_millis(),
        Some("no longer available".to_owned()),
    );

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alpha = row(&body, "alpha");
    assert_eq!(alpha["unavailable"]["kind"], "model_unavailable", "{body}");
    assert!(
        alpha["unavailable"]["untilMs"].as_i64().is_some(),
        "untilMs is epoch ms: {body}"
    );
    assert_eq!(
        alpha["unavailable"]["message"], "no longer available",
        "{body}"
    );
    assert!(
        row(&body, "beta").get("unavailable").is_none(),
        "only the marked model is unavailable: {body}"
    );
    let entries = body["data"]["modelHealth"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "{body}");
    assert_eq!(entries[0]["providerID"], "test");
    assert_eq!(entries[0]["id"], "alpha");
    assert_eq!(entries[0]["reference"], "test/alpha");
    assert_eq!(entries[0]["kind"], "model_unavailable");
    assert!(entries[0]["untilMs"].as_i64().is_some(), "{body}");

    // Unmarking is what a config reload/repair does; both surfaces go away.
    health.clear();
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(row(&body, "alpha").get("unavailable").is_none(), "{body}");
    assert!(body["data"].get("modelHealth").is_none(), "{body}");
}

#[tokio::test]
async fn registry_reports_key_health_and_drops_it_when_the_key_recovers() {
    let harness = harness(json!({}), None).await;
    let (app, _health, pool) = attach_runtime(&harness.state);

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["data"].get("keyHealth").is_none(),
        "a clean key pool omits `keyHealth` (never null): {body}"
    );

    let now = escape_types::now_millis();
    pool.mark(
        "test",
        Some("cred_alpha"),
        escape_llm::FailureKind::Quota,
        now,
    );

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body["data"]["keyHealth"]
        .as_array()
        .unwrap_or_else(|| panic!("expected keyHealth: {body}"));
    assert_eq!(entries.len(), 1, "{body}");
    assert_eq!(entries[0]["providerID"], "test");
    assert_eq!(entries[0]["credentialID"], "cred_alpha");
    assert_eq!(entries[0]["kind"], "quota");
    assert_eq!(entries[0]["failures"], 1);
    assert!(
        entries[0]["untilMs"]
            .as_i64()
            .is_some_and(|until| until > now),
        "untilMs is a future epoch ms: {body}"
    );
    // A cooling key must not hide the model it serves: the credential axis and
    // the model axis are separate.
    assert!(
        row(&body, "alpha").get("unavailable").is_none(),
        "a key cooldown must not retire a model: {body}"
    );
    assert!(body["data"].get("modelHealth").is_none(), "{body}");

    // An environment key has no stored credential, so `credentialID` is omitted.
    pool.mark("test", None, escape_llm::FailureKind::Auth, now);
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body["data"]["keyHealth"].as_array().expect("entries");
    let env_entry = entries
        .iter()
        .find(|entry| entry.get("credentialID").is_none())
        .unwrap_or_else(|| panic!("expected an env-key entry: {body}"));
    assert_eq!(env_entry["kind"], "auth", "{body}");

    pool.clear();
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["data"].get("keyHealth").is_none(), "{body}");
}

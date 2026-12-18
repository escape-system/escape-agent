use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_llm::ProviderRateLimit;
use escape_store::{CredentialPatch, NewCredential, NewMessage, NewSession, Store};
use escape_types::now_millis;
use serde_json::{Value, json};
use tower::ServiceExt;

/// Append one assistant usage row for `provider_id` to a fresh session.
pub(crate) async fn seed_usage(store: &Store, session_id: &str, provider_id: &str, age_ms: i64) {
    let now = now_millis();
    let created = now - age_ms;
    let exists = store.get_session(session_id).await.unwrap().is_some();
    if !exists {
        store
            .create_session(NewSession {
                id: session_id.to_owned(),
                parent_id: None,
                project_id: "prj_quota".to_owned(),
                directory: std::env::temp_dir().to_string_lossy().into_owned(),
                title: Some("Quota extra history".to_owned()),
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created: now - age_ms - 1_000,
            })
            .await
            .unwrap();
    }
    let id = format!("msg_{session_id}_{created}");
    store
        .append_message(NewMessage {
            id,
            session_id: session_id.to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": { "providerID": provider_id, "id": "extra-model" },
                "tokens": { "input": 10, "output": 5, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                "cost": 0.10,
                "time": { "created": created, "completed": created + 100 }
            }),
            time_created: created,
        })
        .await
        .unwrap();
}

/// Deactivate one credential row, asserting the store applied the patch.
pub(crate) async fn deactivate_credential(store: &Store, id: &str) {
    let patched = store
        .update_credential(
            id,
            CredentialPatch {
                label: None,
                value: None,
                active: Some(false),
            },
        )
        .await
        .unwrap()
        .expect("credential exists");
    assert_eq!(patched["active"], false, "{patched:?}");
}

/// Create a credential row that is then deactivated.
///
/// `create_credential` always activates the first row of an integration, so a
/// deactivation has to be a second, explicit patch.
pub(crate) async fn seed_inactive_credential(
    store: &Store,
    id: &str,
    integration_id: &str,
    key: &str,
) {
    store
        .create_credential(NewCredential {
            id: Some(id.to_owned()),
            integration_id: integration_id.to_owned(),
            label: Some("deactivated".to_owned()),
            value: json!({ "type": "key", "key": key }),
            active: Some(true),
        })
        .await
        .unwrap();
    deactivate_credential(store, id).await;
}

pub(crate) fn provider_ids(body: &Value) -> Vec<String> {
    body["data"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["providerID"].as_str().map(str::to_owned))
        .collect()
}

pub(crate) fn assert_absent(body: &Value, provider_id: &str) {
    let ids = provider_ids(body);
    assert!(
        !ids.iter().any(|id| id == provider_id),
        "{provider_id} must be absent, got {ids:?}"
    );
}

pub(crate) async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 21).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    (status, value)
}

pub(crate) fn assert_no_nulls(value: &Value, path: &str) {
    match value {
        Value::Null => panic!("unexpected JSON null at {path}"),
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                assert_no_nulls(item, &format!("{path}[{idx}]"));
            }
        }
        Value::Object(map) => {
            for (key, val) in map {
                assert_no_nulls(val, &format!("{path}.{key}"));
            }
        }
        _ => {}
    }
}

pub(crate) fn find_provider<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["data"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["providerID"] == id)
        .unwrap_or_else(|| panic!("missing provider {id} in {body}"))
}

/// A captured rate-limit header snapshot for `provider_id`.
pub(crate) fn rate_limit_snapshot(provider_id: &str) -> ProviderRateLimit {
    let now = now_millis();
    ProviderRateLimit {
        provider_id: provider_id.to_owned(),
        credential_id: None,
        model_id: "captured-model".to_owned(),
        observed_at_ms: now,
        status: 200,
        requests_limit: Some(60),
        requests_remaining: Some(59),
        requests_reset_at_ms: Some(now + 60_000),
        requests_reset_raw: Some("60s".to_owned()),
        tokens_limit: None,
        tokens_remaining: None,
        tokens_reset_at_ms: None,
        tokens_reset_raw: None,
        retry_after_ms: None,
    }
}

use axum::http::{Method, StatusCode};
use oc_server::router;
use serde_json::json;

use crate::support::{call, credentials, demo_integration_id, harness, provider_ids};

#[tokio::test]
async fn integration_list_derives_from_providers_and_mcp() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(&app, Method::GET, "/api/integration", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string(), "{body:?}");
    let rows = body["data"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        !rows.iter().any(|row| row["id"] == "off"),
        "disabled provider must not be listed: {rows:?}"
    );

    let provider = rows
        .iter()
        .find(|row| row["id"] == "test")
        .expect("configured provider row");
    assert_eq!(provider["name"], "Test Provider");
    let methods = provider["methods"].as_array().unwrap();
    assert!(
        methods
            .iter()
            .any(|method| method["type"] == "key" && method["label"] == "Manually enter API Key"),
        "{methods:?}"
    );
    assert!(
        methods
            .iter()
            .any(|method| method["type"] == "env"
                && method["names"] == json!(["OC_TEST_PROVIDER_KEY"])),
        "{methods:?}"
    );

    // The catalog provider is present even though nothing configures it.
    let catalog_only = rows
        .iter()
        .find(|row| row["id"] == "catalog-only")
        .expect("catalog provider row");
    assert_eq!(catalog_only["name"], "Catalog Only");
    let methods = catalog_only["methods"].as_array().unwrap();
    assert_eq!(methods.len(), 2, "{methods:?}");
    assert_eq!(methods[0]["type"], "key");
    assert_eq!(methods[1]["type"], "env");
    assert_eq!(
        methods[1]["names"],
        json!(["OC_TEST_CATALOG_ONLY_KEY_UNSET"])
    );

    let mcp = rows
        .iter()
        .find(|row| row["metadata"]["source"] == "mcp")
        .expect("remote MCP row");
    assert_eq!(mcp["name"], "demo");
    assert!(mcp["id"].as_str().unwrap().starts_with("mcp_"), "{mcp:?}");
    let methods = mcp["methods"].as_array().unwrap();
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0]["type"], "oauth");
    assert_eq!(methods[0]["id"], mcp["id"]);

    let (status, body) = call(&app, Method::GET, "/api/integration/test", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["id"], "test");

    let (status, body) = call(&app, Method::GET, "/api/integration/unknown", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "IntegrationNotFoundError");
    assert_eq!(body["integrationID"], "unknown");
}

#[tokio::test]
async fn catalog_provider_connects_and_becomes_available() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    // Present in the registry and connectable before any credential exists.
    let (status, body) = call(&app, Method::GET, "/api/integration/catalog-only", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let row = body.unwrap()["data"].clone();
    assert_eq!(row["name"], "Catalog Only");
    assert!(
        row["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|method| method["type"] == "key"),
        "{row:?}"
    );

    // Not offered by /api/provider yet: no config, credential or env var.
    let (status, body) = call(&app, Method::GET, "/api/provider", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let available = provider_ids(&body.unwrap());
    assert!(
        !available.iter().any(|id| id == "catalog-only"),
        "{available:?}"
    );

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/catalog-only/connect/key",
        Some(json!({"key": "sk-catalog"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let entries = credentials(&app).await;
    assert!(
        entries
            .iter()
            .any(|entry| entry["integrationID"] == "catalog-only"
                && entry["value"]["key"] == "sk-catalog"),
        "{entries:?}"
    );

    // The stored credential makes the provider available to the model routes.
    let (status, body) = call(&app, Method::GET, "/api/provider", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let available = provider_ids(&body.unwrap());
    assert!(
        available.iter().any(|id| id == "catalog-only"),
        "{available:?}"
    );

    let (status, body) = call(&app, Method::GET, "/api/provider/catalog-only", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["id"], "catalog-only");

    // And the connection is visible on the integration row.
    let (_, body) = call(&app, Method::GET, "/api/integration/catalog-only", None).await;
    let connections = body.unwrap()["data"]["connections"].clone();
    let first = &connections.as_array().unwrap()[0];
    assert_eq!(first["type"], "credential");
    assert_eq!(first["method"], "key");
}

#[tokio::test]
async fn connect_key_stores_a_credential() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/test/connect/key",
        Some(json!({"key": "sk-live"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let entries = credentials(&app).await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["integrationID"], "test");
    // The first unnamed credential takes the integration name, like upstream.
    assert_eq!(entries[0]["label"], "Test Provider");
    assert_eq!(
        entries[0]["value"],
        json!({"type": "key", "key": "sk-live"})
    );

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/integration/test/connect/key",
        Some(json!({"key": "sk-live-2", "label": "second"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let labels: Vec<String> = credentials(&app)
        .await
        .iter()
        .map(|entry| entry["label"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        labels.iter().any(|label| label == "Test Provider"),
        "{labels:?}"
    );
    assert!(labels.iter().any(|label| label == "second"), "{labels:?}");

    // The connection shows up on the integration, newest first.
    let (_, body) = call(&app, Method::GET, "/api/integration/test", None).await;
    let connections = body.unwrap()["data"]["connections"].clone();
    let first = &connections.as_array().unwrap()[0];
    assert_eq!(first["type"], "credential");
    assert_eq!(first["label"], "second");
    assert_eq!(first["method"], "key");

    // A non-empty answer has nowhere to go: the key method has no form.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/test/connect/key",
        Some(json!({"key": "sk", "answer": {"a": "b"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/missing/connect/key",
        Some(json!({"key": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "IntegrationNotFoundError");

    // The remote MCP server registers only an OAuth method.
    let mcp_id = demo_integration_id(&app).await;
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/integration/{mcp_id}/connect/key"),
        Some(json!({"key": "sk"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    // A malformed body is a schema error, not a silent success.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/test/connect/key",
        Some(json!({"key": "sk", "unknown": true})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "SchemaError");
}

#[tokio::test]
async fn connect_external_needs_a_registered_method() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/test/connect/external",
        Some(json!({"methodID": "ext-1"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "InvalidRequestError");
    assert_eq!(body["kind"], "integration_authorization");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/missing/connect/external",
        Some(json!({"methodID": "ext-1"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "IntegrationNotFoundError");
}

#[tokio::test]
async fn oauth_and_command_routes_report_missing_engines() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let mcp_id = demo_integration_id(&app).await;

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/integration/{mcp_id}/connect/oauth"),
        Some(json!({"methodID": mcp_id})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "NotImplementedError");

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/integration/{mcp_id}/connect/oauth"),
        Some(json!({"methodID": "other"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/integration/{mcp_id}/connect/oauth/att_1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "IntegrationAttemptNotFoundError");
    assert_eq!(body["integrationID"], mcp_id);
    assert_eq!(body["attemptID"], "att_1");

    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/integration/{mcp_id}/connect/oauth/att_1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/integration/{mcp_id}/connect/oauth/att_1/complete"),
        Some(json!({"code": "abc"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "IntegrationAttemptNotFoundError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/test/connect/command",
        Some(json!({"methodID": "cmd-1"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/integration/test/connect/command/att_2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "IntegrationAttemptNotFoundError");

    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/integration/test/connect/command/att_2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn wellknown_discovery_is_unconfigured() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/experimental/integration/wellknown",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/integration/wellknown",
        Some(json!({"url": "https://example.com/.well-known/opencode"})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/integration/wellknown",
        Some(json!({"url": "file:///etc/passwd"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/integration/wellknown",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "SchemaError");
}

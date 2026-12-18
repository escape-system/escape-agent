use axum::http::{Method, StatusCode};
use escape_server::{AppState, router};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::support::{call, credentials, harness};

#[tokio::test]
async fn credential_lifecycle() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/credential",
        Some(json!({
            "id": "cred_test",
            "integrationID": "test",
            "label": "mine",
            "value": {"type": "key", "key": "sk-1"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let entry = body.unwrap()["data"].clone();
    assert_eq!(entry["id"], "cred_test");
    assert_eq!(entry["integrationID"], "test");
    assert_eq!(entry["label"], "mine");
    assert_eq!(entry["active"], json!(true));
    assert_eq!(entry["value"], json!({"type": "key", "key": "sk-1"}));

    let listed = credentials(&app).await;
    assert_eq!(listed.len(), 1, "{listed:?}");

    let (status, body) = call(&app, Method::GET, "/api/credential/cred_test", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"]["id"], "cred_test");

    let (status, body) = call(
        &app,
        Method::PATCH,
        "/api/credential/cred_test",
        Some(json!({"label": "renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
    assert!(body.is_none());

    let (_, body) = call(&app, Method::GET, "/api/credential/cred_test", None).await;
    assert_eq!(body.unwrap()["data"]["label"], "renamed");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/credential/cred_test/activate",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");

    let (status, body) = call(&app, Method::DELETE, "/api/credential/cred_test", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
    assert!(body.is_none());

    let (status, body) = call(&app, Method::GET, "/api/credential/cred_test", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "NotFoundError");

    // Unknown credentials are the upstream no-op for update, activate and
    // remove; only the extra `GET` reports the missing row.
    for (method, uri) in [
        (Method::DELETE, "/api/credential/cred_missing"),
        (Method::POST, "/api/credential/cred_missing/activate"),
    ] {
        let (status, body) = call(&app, method, uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{uri}: {body:?}");
    }
    let (status, _) = call(
        &app,
        Method::PATCH,
        "/api/credential/cred_missing",
        Some(json!({"label": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn activate_switches_the_integration_selection() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    for (id, activate) in [("cred_a", None), ("cred_b", Some(false))] {
        let mut body = json!({
            "id": id,
            "integrationID": "test",
            "value": {"type": "key", "key": "sk"},
        });
        if let Some(activate) = activate {
            body["activate"] = json!(activate);
        }
        let (status, response) = call(&app, Method::POST, "/api/credential", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{response:?}");
    }

    let flags: Vec<(String, bool)> = credentials(&app)
        .await
        .iter()
        .map(|entry| {
            (
                entry["id"].as_str().unwrap().to_owned(),
                entry["active"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        flags,
        vec![("cred_a".to_owned(), true), ("cred_b".to_owned(), false)]
    );

    let (status, _) = call(&app, Method::POST, "/api/credential/cred_b/activate", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let flags: Vec<(String, bool)> = credentials(&app)
        .await
        .iter()
        .map(|entry| {
            (
                entry["id"].as_str().unwrap().to_owned(),
                entry["active"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        flags,
        vec![("cred_a".to_owned(), false), ("cred_b".to_owned(), true)]
    );
}

#[tokio::test]
async fn credential_create_conflicts_and_schema_errors() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let body = json!({
        "id": "cred_dup",
        "integrationID": "test",
        "value": {"type": "key", "key": "sk"}
    });
    let (status, _) = call(&app, Method::POST, "/api/credential", Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK);

    let (status, response) = call(&app, Method::POST, "/api/credential", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let body = response.unwrap();
    assert_eq!(body["_tag"], "ConflictError");
    assert_eq!(body["resource"], "cred_dup");

    for invalid in [
        json!({"integrationID": "test", "value": {"type": "nope"}}),
        json!({"integrationID": "test"}),
        json!({"integrationID": "test", "value": {"type": "key", "key": "sk"}, "extra": 1}),
        json!({"integrationID": "test", "value": {"type": "key", "key": "sk", "extra": 1}}),
        json!({"integrationID": "test", "value": {"type": "key", "key": 1}}),
        json!({"integrationID": "test", "value": "sk"}),
        json!({"value": {"type": "key", "key": "sk"}}),
    ] {
        let (status, response) = call(&app, Method::POST, "/api/credential", Some(invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response:?}");
        assert_eq!(response.unwrap()["_tag"], "SchemaError");
    }

    let (status, response) = call(
        &app,
        Method::PATCH,
        "/api/credential/cred_dup",
        Some(json!({"label": "x", "value": "nope"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response.unwrap()["_tag"], "SchemaError");
}

#[tokio::test]
async fn oauth_and_external_values_round_trip() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/credential",
        Some(json!({
            "integrationID": "demo",
            "value": {
                "type": "oauth",
                "methodID": "m1",
                "refresh": "r",
                "access": "a",
                "expires": 1234,
                "metadata": {"scope": "read"}
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let entry = body.unwrap()["data"].clone();
    assert_eq!(
        entry["value"],
        json!({
            "type": "oauth",
            "methodID": "m1",
            "refresh": "r",
            "access": "a",
            "expires": 1234,
            "metadata": {"scope": "read"}
        })
    );

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/credential",
        Some(json!({
            "integrationID": "demo",
            "value": {"type": "external", "methodID": "m2"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let entry = body.unwrap()["data"].clone();
    assert_eq!(
        entry["value"],
        json!({"type": "external", "methodID": "m2"})
    );
    assert!(
        entry["value"].get("metadata").is_none(),
        "absent metadata must be omitted: {entry:?}"
    );
}

#[tokio::test]
async fn credential_store_absence_is_503() {
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        directory.path().to_path_buf(),
    );
    let app = router(state);
    let (status, body) = call(&app, Method::GET, "/api/credential", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    // The registry is readable without a store: there is nothing to list, and an
    // unknown id is still the documented 404.
    let (status, body) = call(&app, Method::GET, "/api/integration", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["data"], json!([]));

    let (status, body) = call(&app, Method::GET, "/api/integration/none", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "IntegrationNotFoundError");
}

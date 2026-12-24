use axum::http::{Method, StatusCode};
use escape_server::{AppState, router};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::support::{call, data, harness};

#[tokio::test]
async fn boxes_crud_search_and_errors() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "tooling",
            "description": "Package manager choice",
            "content": "Use pnpm for installs",
            "tags": ["tooling"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "write failed: {body:?}");
    let item = data(body);
    let id = item["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("box_"));
    assert_eq!(item["scope"], "project");
    assert_eq!(item["projectID"], "prj_test");
    assert_eq!(item["description"], "Package manager choice");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/boxes?scope=project&sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data(body).as_array().unwrap().len(), 1);

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/boxes?scope=project&sessionID=ses_root&query=pnpm",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search failed: {body:?}");
    let hits = data(body);
    let hit = &hits.as_array().unwrap()[0];
    assert_eq!(hit["id"], id.as_str());
    assert_eq!(hit["content"], "Use pnpm for installs");

    let (status, _) = call(
        &harness.app,
        Method::DELETE,
        &format!("/api/experimental/boxes/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(
        &harness.app,
        Method::DELETE,
        &format!("/api/experimental/boxes/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "second delete: {body:?}");

    // `expectedRevision: 0` is treated as unset, matching BoxWriteTool.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "zero-rev",
            "description": "Zero revision ignored",
            "content": "created despite expectedRevision 0",
            "expectedRevision": 0,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "expectedRevision=0: {body:?}");
    assert_eq!(data(body)["revision"], 1);
}

#[tokio::test]
async fn boxes_reject_invalid_description_secret_and_oversized_content() {
    let harness = harness().await;

    // Missing description on project scope rejected.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "no-desc",
            "content": "missing description"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "missing description: {body:?}"
    );

    // Credential secrets rejected on project scope.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "secret-leak",
            "description": "Leaked token",
            "content": "api_key=abc123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "secret: {body:?}");

    let long = "x".repeat(escape_store::MAX_BOX_CHARS + 1);
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "too-long",
            "description": "Too long",
            "content": long
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "too long: {body:?}");
}

#[tokio::test]
async fn boxes_route_is_503_without_store() {
    let db = tempfile::tempdir().unwrap();
    let app = router(AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: None,
            urls: vec![],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        db.path().to_path_buf(),
    ));
    let (status, body) = call(&app, Method::GET, "/api/experimental/boxes", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ServiceUnavailableError");
}

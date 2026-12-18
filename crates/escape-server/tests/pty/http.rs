use axum::http::{Method, StatusCode};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};

use crate::support::{call, create_pty, harness, mint, shell};

#[tokio::test]
async fn http_crud_round_trip() {
    let harness = harness().await;
    let Some((id, created)) = create_pty(&harness).await else {
        return;
    };

    let info = &created["data"];
    assert_eq!(info["id"], id.as_str());
    assert_eq!(info["title"], "test terminal");
    assert_eq!(info["status"], "running");
    assert_eq!(info["command"], shell());
    assert!(info["args"].is_array());
    assert!(info["cwd"].as_str().is_some_and(|cwd| !cwd.is_empty()));
    assert!(info["pid"].as_u64().is_some_and(|pid| pid > 0));
    // The wire `Pty` has no size/timestamp fields.
    assert!(info.get("cols").is_none());
    assert!(info.get("created").is_none());
    assert!(created["location"]["directory"].is_string());

    let (status, list) = call(&harness.state, Method::GET, "/api/pty", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id.as_str()),
        "{list}"
    );

    let (status, got) = call(
        &harness.state,
        Method::GET,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["data"]["id"], id.as_str());

    let (status, resized) = call(
        &harness.state,
        Method::PUT,
        &format!("/api/pty/{id}"),
        Some(json!({ "size": { "rows": 30, "cols": 100 } })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resized}");
    assert_eq!(resized["data"]["id"], id.as_str());

    let (status, renamed) = call(
        &harness.state,
        Method::PUT,
        &format!("/api/pty/{id}"),
        Some(json!({ "title": "renamed" })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["data"]["title"], "renamed");

    // Title and size in one body both apply.
    let (status, updated) = call(
        &harness.state,
        Method::PUT,
        &format!("/api/pty/{id}"),
        Some(json!({ "title": "both", "size": { "rows": 40, "cols": 120 } })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["data"]["title"], "both");

    let (status, body) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(body, Value::Null);

    let (status, missing) = call(
        &harness.state,
        Method::GET,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["_tag"], "PtyNotFoundError");

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn manager_absent_is_503() {
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: None,
            urls: Vec::new(),
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        std::env::temp_dir(),
    );
    let (status, body) = call(&state, Method::GET, "/api/pty", None, false).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["_tag"], "ServiceUnavailableError");
}

#[tokio::test]
async fn connect_token_requires_header_and_known_pty() {
    let harness = harness().await;
    let Some((id, _)) = create_pty(&harness).await else {
        return;
    };

    let (status, body) = call(
        &harness.state,
        Method::POST,
        &format!("/api/pty/{id}/connect-token"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["_tag"], "ForbiddenError");

    let (status, _) = call(
        &harness.state,
        Method::POST,
        "/api/pty/pty_missing/connect-token",
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let token = mint(&harness, &id).await;
    assert!(!token.is_empty());
}

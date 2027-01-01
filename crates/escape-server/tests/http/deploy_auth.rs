//! `/api/job/deploy` protected-layer authentication checks.

use std::path::Path;

use axum::http::{Method, StatusCode};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::waits_support::call;

fn app_for(directory: &Path, password: Option<&str>) -> axum::Router {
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
        password.map(str::to_owned),
        directory.to_path_buf(),
    )
    .without_web_dist();
    escape_server::router(state)
}

#[tokio::test]
async fn deploy_route_is_protected_by_auth() {
    let temp = tempfile::tempdir().expect("temp dir");
    let work = temp.path().join("locked");
    std::fs::create_dir_all(&work).expect("work dir");
    let app = app_for(&work, Some("secret-password"));
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body:?}");
    assert_eq!(body.expect("error")["_tag"], "UnauthorizedError");

    for path in ["/api/job/deploy", "/api/job/deploy/job_secret"] {
        let (status, body) = call(&app, Method::GET, path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} => {body:?}");
        assert_eq!(body.expect("error")["_tag"], "UnauthorizedError");
    }
}

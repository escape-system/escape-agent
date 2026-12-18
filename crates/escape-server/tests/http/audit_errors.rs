//! Session Audit route error statuses: runtime absent 503 and protected auth.

use axum::http::{Method, StatusCode};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};

use crate::mission_support::offline_harness;
use crate::waits_support::call;

#[tokio::test]
async fn audit_route_without_runtime_is_503_and_auth_is_401() {
    let offline = offline_harness().await;
    let (status, body) = call(
        &offline.app,
        Method::GET,
        &format!("/api/session/{}/audit", offline.session),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.expect("503 body")["_tag"], "ServiceUnavailableError");

    let temp = tempfile::tempdir().expect("temp dir");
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
        Some("secret-password".to_owned()),
        temp.path().to_path_buf(),
    )
    .without_web_dist();
    let app = escape_server::router(state);
    let (status, body) = call(&app, Method::GET, "/api/session/ses_x/audit", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body:?}");
    assert_eq!(body.expect("401 body")["_tag"], "UnauthorizedError");
}

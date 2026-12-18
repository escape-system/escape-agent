use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{authenticate, harness, send};

#[tokio::test]
async fn all_three_routes_require_basic_auth() {
    let harness = harness(json!({}), Some("secret")).await;
    let app = router(harness.state);

    for (method, uri) in [
        (Method::GET, "/api/models/registry"),
        (Method::PUT, "/api/config/models"),
        (Method::GET, "/api/experimental/usage/models"),
    ] {
        let (status, _, body) = send(&app, method.clone(), uri, Some(json!({})), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body}");
        assert_eq!(body["_tag"], "UnauthorizedError", "{uri}");
    }

    let token = authenticate("secret");
    let (status, _, body) = send(
        &app,
        Method::GET,
        "/api/models/registry",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

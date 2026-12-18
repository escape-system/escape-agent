use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::{Value, json};

use crate::support::{call, harness};

#[tokio::test]
async fn truthful_list_routes() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    for route in [
        "/api/form",
        "/api/shell",
        "/api/integration",
        "/api/websearch/provider",
    ] {
        let (status, body) = call(&app, Method::GET, route, None, None).await;
        assert_eq!(status, StatusCode::OK, "{route}");
        let body = body.unwrap();
        assert!(
            body["location"]["directory"].is_string(),
            "{route}: {body:?}"
        );
        assert_eq!(body["data"], json!([]), "{route}");
    }

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/experimental/usage/limits",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    assert_eq!(body["data"], Value::Null);

    let (status, body) = call(&app, Method::GET, "/api/credential", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap(), json!({"data": []}));

    let (status, body) = call(&app, Method::GET, "/api/mcp", None, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ServiceUnavailableError");
    assert_eq!(body["message"], "MCP manager not attached");

    let (status, _) = call(&app, Method::GET, "/api/reference", None, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

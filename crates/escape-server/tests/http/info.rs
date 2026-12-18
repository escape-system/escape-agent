use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{Request, StatusCode};
use escape_server::router;
use tower::ServiceExt;

use crate::support::{json_body, state};

#[tokio::test]
async fn info_has_the_upstream_shape() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["version"], "0.0.0-test");
    assert_eq!(body["pid"], 4242);
    assert!(body["paths"]["tmp"].is_string());
    assert!(body.get("capabilities").is_none());
}

#[tokio::test]
async fn location_is_a_bare_public_info_value() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .uri("/api/location")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert!(body["directory"].is_string());
    assert!(body["project"]["id"].as_str().unwrap().starts_with("prj_"));
    assert!(body["project"]["canonical"].is_string());
    assert!(body.get("location").is_none());
    assert!(body.get("data").is_none());
}

#[tokio::test]
async fn location_honours_the_query_and_rejects_missing_directories() {
    let app = router(state(None));
    let directory = tempfile::tempdir().unwrap();
    let uri = format!(
        "/api/location?location%5Bdirectory%5D={}",
        directory.path().to_string_lossy().replace('\\', "%5C")
    );
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(
        body["directory"].as_str().unwrap(),
        directory.path().to_string_lossy()
    );

    let missing = tempfile::tempdir().unwrap().path().join("gone");
    let uri = format!(
        "/api/location?location%5Bdirectory%5D={}",
        missing.to_string_lossy().replace('\\', "%5C")
    );
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = json_body(response).await;
    assert_eq!(body["_tag"], "LocationNotFoundError");
    assert!(body["location"]["directory"].is_string());
}

#[tokio::test]
async fn unknown_api_and_spa_fallbacks_are_distinct() {
    let app = router(state(None));

    let api = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api.status(), StatusCode::NOT_FOUND);
    let body = json_body(api).await;
    assert_eq!(body["_tag"], "NotFoundError");

    let page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        page.headers().get(CONTENT_TYPE).unwrap(),
        "text/plain; charset=utf-8"
    );

    let method = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(method.status(), StatusCode::METHOD_NOT_ALLOWED);
}

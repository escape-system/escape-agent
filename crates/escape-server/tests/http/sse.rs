use std::time::Duration;

use axum::body::Body;
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE};
use axum::http::{Request, StatusCode};
use escape_server::router;
use escape_types::EventEnvelope;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::support::state;

#[tokio::test]
async fn sse_first_frame_is_connected_and_live_events_follow() {
    let state = state(None);
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/event")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    let mut body = response.into_body();

    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = String::from_utf8(first.into_data().unwrap().to_vec()).unwrap();
    assert!(first.starts_with("data: "), "unexpected frame: {first:?}");
    assert!(first.contains("\"type\":\"server.connected\""));
    assert!(!first.contains("\"created\""));

    state.publish(EventEnvelope::now("test.event", json!({"ok": true})));
    let second = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let second = String::from_utf8(second.into_data().unwrap().to_vec()).unwrap();
    assert!(
        second.contains("\"type\":\"test.event\""),
        "unexpected: {second:?}"
    );
    assert!(second.contains("\"created\""));
}

#[tokio::test]
async fn sse_filters_live_events_by_type() {
    let state = state(None);
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/event?types=test.keep&types=test.other,test.comma")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = String::from_utf8(first.into_data().unwrap().to_vec()).unwrap();
    assert!(first.contains("\"type\":\"server.connected\""));

    state.publish(EventEnvelope::now("test.drop", json!({})));
    state.publish(EventEnvelope::now("test.keep", json!({})));
    state.publish(EventEnvelope::now("test.other", json!({})));
    state.publish(EventEnvelope::now("test.comma", json!({})));

    let mut types = Vec::new();
    for _ in 0..3 {
        let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
        let value: Value =
            serde_json::from_str(text.strip_prefix("data: ").expect("data frame").trim_end())
                .unwrap();
        types.push(value["type"].as_str().unwrap().to_owned());
    }
    assert_eq!(types, vec!["test.keep", "test.other", "test.comma"]);
}

#[tokio::test]
async fn sse_overflow_ends_the_stream() {
    let state = state(None);
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/event")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    // Drain the mandatory first frame, then overflow the 4096-slot broadcast
    // backlog without polling: the subscriber must receive `server.lagged`
    // and then be closed, never silently skipping events.
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8(first.into_data().unwrap().to_vec())
            .unwrap()
            .contains("\"type\":\"server.connected\"")
    );
    for index in 0..5000 {
        state.publish(EventEnvelope::now("test.flood", json!(index)));
    }

    let lagged = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let lagged = String::from_utf8(lagged.into_data().unwrap().to_vec()).unwrap();
    let lagged_json: Value = serde_json::from_str(
        lagged
            .strip_prefix("data: ")
            .expect("data frame")
            .trim_end(),
    )
    .unwrap();
    assert_eq!(lagged_json["type"], "server.lagged");
    assert!(
        lagged_json["data"]["lagged"].as_u64().unwrap_or(0) > 0,
        "expected positive lagged count: {lagged_json}"
    );

    let next = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap();
    assert!(next.is_none(), "lagged stream must end after server.lagged");
}

/// SSE must never be compressed or buffered, even when the client offers gzip:
/// the compression layer wraps only the static fallback router.
#[tokio::test]
async fn sse_is_never_compressed() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .uri("/api/event")
                .header(ACCEPT_ENCODING, "gzip, br")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    assert!(
        !response.headers().contains_key(CONTENT_ENCODING),
        "SSE must stay uncompressed at the HTTP layer"
    );
    assert_eq!(
        response.headers().get("cache-control").unwrap(),
        "no-cache, no-transform"
    );

    let mut body = response.into_body();
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = first.into_data().unwrap();
    let first = String::from_utf8_lossy(&first);
    assert!(
        first.contains("\"type\":\"server.connected\""),
        "unexpected first frame: {first:?}"
    );
}

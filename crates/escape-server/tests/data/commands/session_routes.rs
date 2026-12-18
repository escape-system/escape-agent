use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{SseReader, call, create_session, harness, session_id, sse};

#[tokio::test]
async fn agent_model_and_move_emit_events() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/agent"),
        Some(json!({"agent": "nope"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "AgentNotFoundError");
    assert_eq!(body["agentID"], "nope");

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/agent"),
        Some(json!({"agent": "plan"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/model"),
        Some(json!({"model": {"providerID": "test", "id": "model"}})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let target = tempfile::tempdir().unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/move"),
        Some(json!({"directory": target.path().to_string_lossy()})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, body) = call(&app, Method::GET, &format!("/api/session/{sid}"), None).await;
    let session = body.unwrap()["data"].clone();
    // `plan` is a legacy alias: the route resolves it through
    // `normalize_agent_id`, so the canonical id is what gets persisted.
    assert_eq!(session["agent"], "architect");
    assert_eq!(session["model"]["providerID"], "test");
    assert_eq!(session["model"]["id"], "model");

    let stream = sse(&app, &format!("/api/session/{sid}/log?after=1")).await;
    let mut reader = SseReader::new(stream);
    let mut types = Vec::new();
    while let Some(event) = reader.next_event().await {
        if event["type"] != "log.synced" {
            types.push(event["type"].as_str().unwrap().to_owned());
        }
    }
    assert_eq!(
        types,
        vec![
            "session.agent.selected",
            "session.model.selected",
            "session.moved"
        ]
    );
}

#[tokio::test]
async fn active_interrupt_and_background_shapes() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let (status, body) = call(&app, Method::GET, "/api/session/active", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap(), json!({"data": {}}));

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/interrupt?resume=true"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap(), json!({"interrupted": false}));

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/background"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/waits"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    let (status, body) = call(&app, Method::GET, "/api/session/ses_missing/waits", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "SessionNotFoundError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/session/ses_missing/background",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "SessionNotFoundError");
}

#[tokio::test]
async fn lane_routes_require_a_service() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(&app, Method::GET, "/api/experimental/lane", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");
}

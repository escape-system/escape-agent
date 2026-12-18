//! HTTP + SSE scenario tests for `GET`/`PUT /api/session/{sid}/flags`
//! and slash commands (`/complex`, `/basic`, `/heavy`).

use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::{Value, json};

use crate::support::{SseReader, call, create_session, harness, session_id, sse};

#[tokio::test]
async fn session_flags_routes_update_levels_heavy_mode_and_sse() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let created = create_session(&app, json!({})).await;
    let sid = session_id(&created);

    // 1. Default flags via GET /api/session/{sid}/flags
    let (get_status, get_body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    assert_eq!(get_status, StatusCode::OK);
    let data = &get_body.unwrap()["data"];
    assert_eq!(data["flags"]["complex"]["enabled"], false);
    assert_eq!(data["flags"]["heavy"]["enabled"], true);
    assert_eq!(data["flags"]["heavy"]["primary"], false);
    assert_eq!(data["effective"]["restrictsRootTools"], false);

    // Subscribe to /api/event before updating flags.
    let mut events = SseReader::new(sse(&app, "/api/event").await);

    // 2. Level 2 Complex restricts root tools until heavy.primary is enabled.
    let (put_status, put_body) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({
            "complex": { "enabled": true, "level": 2 },
            "heavy": { "enabled": true, "primary": false }
        })),
    )
    .await;
    assert_eq!(put_status, StatusCode::OK, "PUT L2 failed: {put_body:?}");
    let put_data = &put_body.unwrap()["data"];
    assert_eq!(put_data["flags"]["complex"]["enabled"], true);
    assert_eq!(put_data["flags"]["complex"]["level"], 2);
    assert_eq!(put_data["effective"]["maxDepth"], 3);
    assert_eq!(put_data["effective"]["restrictsRootTools"], true);

    let mut saw_flags_event = false;
    let mut saw_metadata_event = false;
    for _ in 0..8 {
        let Some(evt) = events.next_event().await else {
            break;
        };
        if evt["type"] == "session.flags.updated" && evt["data"]["sessionID"] == sid {
            saw_flags_event = true;
            assert_eq!(evt["data"]["flags"]["complex"]["level"], 2);
        }
        if evt["type"] == "session.metadata.updated" && evt["data"]["sessionID"] == sid {
            saw_metadata_event = true;
            assert_eq!(evt["data"]["metadata"]["subagentMode"], "complex");
        }
        if saw_flags_event && saw_metadata_event {
            break;
        }
    }
    assert!(saw_flags_event, "missing session.flags.updated SSE event");
    assert!(
        saw_metadata_event,
        "missing session.metadata.updated SSE event"
    );

    // 3. Level 4 unlocks maxDepth 5 and keeps root restrictions strict even when heavy.primary is true.
    let (l4_status, l4_body) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({
            "complex": { "enabled": true, "level": 4 },
            "heavy": { "enabled": true, "primary": true }
        })),
    )
    .await;
    assert_eq!(l4_status, StatusCode::OK);
    let l4_data = &l4_body.unwrap()["data"];
    assert_eq!(l4_data["effective"]["maxDepth"], 5);
    assert_eq!(l4_data["effective"]["heavyPrimary"], true);
    assert_eq!(l4_data["effective"]["restrictsRootTools"], true);

    // 4. Level 1 (Assisted) leaves direct root tools open while keeping heavyPrimary active.
    let (l1_status, l1_body) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({
            "complex": { "enabled": true, "level": 1 },
            "heavy": { "enabled": true, "primary": true }
        })),
    )
    .await;
    assert_eq!(l1_status, StatusCode::OK);
    let l1_data = &l1_body.unwrap()["data"];
    assert_eq!(l1_data["effective"]["maxDepth"], 2);
    assert_eq!(l1_data["effective"]["heavyPrimary"], true);
    assert_eq!(l1_data["effective"]["restrictsRootTools"], false);
}

#[tokio::test]
async fn heavy_and_complex_slash_commands_synchronize_session_flags() {
    let harness = harness().await;
    let app = router(harness.state.clone());
    let created = create_session(&app, json!({})).await;
    let sid = session_id(&created);

    // Builtin `/command` catalog includes `heavy`.
    let (cmd_list_status, cmd_list_body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(cmd_list_status, StatusCode::OK);
    let list = cmd_list_body.unwrap()["data"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        list.iter().any(|c| c["name"] == "heavy"),
        "expected builtin heavy command in {list:?}"
    );

    // `/heavy primary` enables both heavy subagent and primary whole-file mode.
    let (hp_status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "/heavy primary" })),
    )
    .await;
    assert_eq!(hp_status, StatusCode::OK);

    let (get_status, get_body) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    assert_eq!(get_status, StatusCode::OK);
    let flags: &Value = &get_body.unwrap()["data"]["flags"];
    assert_eq!(flags["heavy"]["enabled"], true);
    assert_eq!(flags["heavy"]["primary"], true);

    // `/heavy off` disables both via /command endpoint as well.
    let (hoff_status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/command"),
        Some(json!({ "name": "heavy", "text": "off" })),
    )
    .await;
    assert_eq!(hoff_status, StatusCode::NO_CONTENT);

    let (_, after_off) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    let flags_off = &after_off.unwrap()["data"]["flags"];
    assert_eq!(flags_off["heavy"]["enabled"], false);
    assert_eq!(flags_off["heavy"]["primary"], false);
}

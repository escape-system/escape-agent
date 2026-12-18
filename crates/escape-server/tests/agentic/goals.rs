use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::support::{call, data, harness};

#[tokio::test]
async fn goal_set_get_patch_history_conflicts() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "Ship the HTTP surface",
            "criteria": ["tests pass"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set failed: {body:?}");
    let goal = data(body);
    let first = goal["id"].as_str().unwrap().to_owned();
    assert!(first.starts_with("gol_"));
    assert_eq!(goal["status"], "active");
    assert_eq!(goal["criteria"][0], "tests pass");
    assert_eq!(goal["model"], "test/alpha");
    // The wire carries integers, never null: one criterion, none satisfied yet.
    assert!(goal["done"].is_i64(), "done must be an integer: {goal:?}");
    assert!(goal["total"].is_i64(), "total must be an integer: {goal:?}");
    assert_eq!(goal["done"], json!(0));
    assert_eq!(goal["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/goal?sessionID=ses_child",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fetched = data(body);
    assert_eq!(fetched["id"], first.as_str());
    assert!(
        fetched["done"].is_i64(),
        "done must be an integer: {fetched:?}"
    );
    assert!(
        fetched["total"].is_i64(),
        "total must be an integer: {fetched:?}"
    );
    assert_eq!(fetched["done"], json!(0));
    assert_eq!(fetched["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first}"),
        Some(json!({"status": "done", "rounds": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch failed: {body:?}");
    let patched = data(body);
    assert_eq!(patched["status"], "done");
    assert_eq!(patched["rounds"], 2);
    // Accepting the goal is the only way a criterion counts as done.
    assert_eq!(patched["done"], json!(1));
    assert_eq!(patched["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/experimental/goal?sessionID={}", harness.root),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let accepted = data(body);
    assert_eq!(accepted["id"], first.as_str());
    assert_eq!(accepted["done"], json!(1));
    assert_eq!(accepted["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/goal/history?sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The history projection derives `done`/`total` from the same row.
    let history = data(body);
    let rows = history.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["done"], json!(1));
    assert_eq!(rows[0]["total"], json!(1));

    let (status, _) = call(
        &harness.app,
        Method::PATCH,
        "/api/experimental/goal/gol_missing",
        Some(json!({"status": "paused"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/goal?sessionID=ses_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(&harness.app, Method::GET, "/api/experimental/goal", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn goal_conflicts_on_reactivation_and_active_root() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "First goal",
            "criteria": ["done"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set failed: {body:?}");
    let first = data(body)["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &harness.app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first}"),
        Some(json!({"status": "done"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch failed: {body:?}");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "Second goal",
            "criteria": ["done"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second set failed: {body:?}");
    let second = data(body)["id"].as_str().unwrap().to_owned();
    assert!(second.starts_with("gol_"));
    assert_ne!(second, first);

    let (status, body) = call(
        &harness.app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first}"),
        Some(json!({"status": "active"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "reactivation: {body:?}");
    assert_eq!(body.unwrap()["_tag"], "ConflictError");

    // The second goal is still active; another active goal must conflict.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "Third goal",
            "criteria": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "active conflict: {body:?}");
}

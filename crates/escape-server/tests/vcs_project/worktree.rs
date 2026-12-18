use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{call, harness};

#[tokio::test]
async fn worktree_list_is_bare_and_checked() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/session",
        Some(json!({"title": "worktree owner"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let project_id = body.unwrap()["data"]["projectID"]
        .as_str()
        .unwrap()
        .to_owned();

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/worktree?projectID={project_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap(), json!([]));

    let (status, body) = call(&app, Method::GET, "/api/worktree", None, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "SchemaError");

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/worktree?projectID=prj_unknown",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "ProjectNotFoundError");
}

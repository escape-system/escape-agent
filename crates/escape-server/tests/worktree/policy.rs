use std::path::Path;

use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{call, git_available, harness, init_repository, list_project, project_id};

#[tokio::test]
async fn worktree_rejects_paths_outside_the_allowed_roots() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let root = harness.directory.path();
    init_repository(root);
    let app = router(harness.state.clone());
    let project = project_id(&app).await;

    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("escape");
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": target.to_string_lossy(),
            "name": "escape",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert!(!target.exists());
    assert_eq!(body.unwrap()["_tag"], "WorktreeError");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": root.join(".worktrees").to_string_lossy(),
            "name": "../escape",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert!(!root.join("escape").exists());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": "relative/worktrees",
            "name": "api",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
}

#[tokio::test]
async fn worktree_unknown_project_is_404_for_every_route() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/worktree?projectID=prj_missing",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ProjectNotFoundError");

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({"projectID": "prj_missing", "name": "api"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/worktree",
        Some(json!({"projectID": "prj_missing", "directory": "/tmp/nope"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/worktree/refresh",
        Some(json!({"projectID": "prj_missing"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn worktree_relative_base_is_rejected_before_git() {
    // Deliberately no git repository: the relative-path policy check must run
    // first, so the response is the base-directory rejection rather than a
    // repository error from a git invocation.
    let harness = harness().await;
    let app = router(harness.state.clone());
    let project = project_id(&app).await;

    let relative = Path::new("relative-worktrees").join("api");
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": relative.to_string_lossy(),
            "name": "api",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "WorktreeError");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("absolute")),
        "expected the absolute-directory rejection, got {body:?}"
    );
    assert!(
        list_project(&app, &project).await.is_empty(),
        "a rejected relative base must not add an inventory row"
    );
}

#[tokio::test]
async fn worktree_absolute_base_outside_the_project_creates_no_inventory_row() {
    // Also git-free: confinement is checked before any repository lookup.
    let harness = harness().await;
    let app = router(harness.state.clone());
    let project = project_id(&app).await;

    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("escape");
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": target.to_string_lossy(),
            "name": "escape",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "WorktreeError");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("outside")),
        "expected the confinement rejection, got {body:?}"
    );
    assert!(!target.exists(), "the rejected base must not be created");
    assert!(
        list_project(&app, &project).await.is_empty(),
        "a rejected base must not add an inventory row"
    );
}

use std::path::Path;

use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{
    call, canonical, git_available, harness, init_repository, list_project, listed_directories,
    porcelain_directories, project_id, require_git,
};

#[tokio::test]
async fn worktree_create_list_and_remove_use_real_rows() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let root = harness.directory.path();
    init_repository(root);
    let app = router(harness.state.clone());
    let project = project_id(&app).await;
    let base = root.join(".worktrees");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": base.to_string_lossy(),
            "name": "api",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    let created = body["directory"]
        .as_str()
        .unwrap_or_else(|| panic!("expected directory: {body:?}"))
        .to_owned();
    assert!(Path::new(&created).join(".git").exists(), "{created}");
    assert_eq!(canonical(&created), canonical(base.join("api")));
    let listed = porcelain_directories(root);
    assert!(listed.contains(&canonical(&created)), "{created}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/worktree?projectID={project}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let listed = listed_directories(&body.unwrap());
    assert_eq!(listed, vec![canonical(&created)], "{listed:?}");

    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/worktree",
        Some(json!({"projectID": project, "directory": created})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
    assert!(!base.join("api").exists());

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/worktree?projectID={project}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert!(listed_directories(&body.unwrap()).is_empty());

    // The row is gone, so a second delete is a 404.
    let (status, _) = call(
        &app,
        Method::DELETE,
        "/api/worktree",
        Some(json!({"projectID": project, "directory": created})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn worktree_delete_unknown_is_404_and_collection_delete_is_204() {
    if !require_git() {
        return;
    }
    let harness = harness().await;
    let root = harness.directory.path();
    init_repository(root);
    let app = router(harness.state.clone());
    let project = project_id(&app).await;
    let base = root.join(".worktrees");

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": base.to_string_lossy(),
            "name": "api",
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let created = body.unwrap()["directory"]
        .as_str()
        .expect("created directory")
        .to_owned();
    assert_eq!(
        list_project(&app, &project).await,
        vec![canonical(&created)]
    );

    // Deleting a directory that is not in the inventory is a 404 and must not
    // touch the rows or the checkout.
    let unknown = base.join("never-created");
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/worktree",
        Some(json!({
            "projectID": project,
            "directory": unknown.to_string_lossy(),
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "WorktreeNotFoundError");
    assert_eq!(body["directory"], unknown.to_string_lossy().as_ref());
    assert_eq!(
        list_project(&app, &project).await,
        vec![canonical(&created)],
        "a 404 delete must leave the inventory intact"
    );
    assert!(Path::new(&created).join(".git").exists());

    // Deleting the collection (no directory) removes every saved worktree.
    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/worktree",
        Some(json!({ "projectID": project })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
    assert!(
        list_project(&app, &project).await.is_empty(),
        "collection delete must empty the inventory"
    );
    assert!(
        !Path::new(&created).exists(),
        "collection delete must remove the checkout"
    );
}

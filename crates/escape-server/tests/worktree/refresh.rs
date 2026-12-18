use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{
    call, canonical, git, git_available, harness, init_repository, insert_row, list_project,
    project_id, refresh,
};

#[tokio::test]
async fn worktree_refresh_excludes_main_worktree_and_heals_inventory() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let root = harness.directory.path();
    init_repository(root);
    let app = router(harness.state.clone());
    let project = project_id(&app).await;

    // The repository exists but has no linked worktree yet: the main working
    // tree is not part of the inventory.
    refresh(&app, &project).await;
    assert!(
        list_project(&app, &project).await.is_empty(),
        "refresh must not list the main working tree"
    );

    let external = root.join(".worktrees").join("external tree");
    std::fs::create_dir_all(external.parent().unwrap()).unwrap();
    let external_text = external.to_string_lossy().into_owned();
    git(
        root,
        &["worktree", "add", "--detach", "--", &external_text, "HEAD"],
    );

    refresh(&app, &project).await;
    assert_eq!(
        list_project(&app, &project).await,
        vec![canonical(&external)],
        "only the linked worktree belongs in the inventory"
    );

    // Refreshing again is idempotent: no duplicate and no main row.
    refresh(&app, &project).await;
    refresh(&app, &project).await;
    assert_eq!(
        list_project(&app, &project).await,
        vec![canonical(&external)]
    );

    // A row naming the main working tree (something a pre-fix refresh saved)
    // is refused by DELETE but healed by the next refresh. Windows spells the
    // path with different case to prove comparison is canonical, not textual.
    let store = harness.state.store().expect("store").as_ref();
    #[cfg(windows)]
    let polluted = root.to_string_lossy().to_uppercase();
    #[cfg(not(windows))]
    let polluted = root.to_string_lossy().into_owned();
    insert_row(store, &project, &polluted).await;
    assert_eq!(list_project(&app, &project).await.len(), 2);

    let (status, body) = call(
        &app,
        Method::DELETE,
        "/api/worktree",
        Some(json!({"projectID": project, "directory": polluted})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "WorktreeError");
    assert_eq!(
        list_project(&app, &project).await.len(),
        2,
        "a refused main-tree delete leaves the row in place"
    );

    refresh(&app, &project).await;
    assert_eq!(
        list_project(&app, &project).await,
        vec![canonical(&external)],
        "refresh must delete a persisted main-worktree row"
    );

    // A checkout that disappears is pruned from the inventory as before.
    std::fs::remove_dir_all(&external).unwrap();
    refresh(&app, &project).await;
    assert!(list_project(&app, &project).await.is_empty());
}

#[tokio::test]
async fn worktree_refresh_for_project_rooted_at_a_linked_worktree_excludes_main_and_self() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let root = harness.directory.path();
    init_repository(root);
    let self_tree = root.join(".worktrees").join("self tree");
    std::fs::create_dir_all(self_tree.parent().unwrap()).unwrap();
    let self_text = self_tree.to_string_lossy().into_owned();
    git(
        root,
        &["worktree", "add", "--detach", "--", &self_text, "HEAD"],
    );

    let app = router(harness.state.clone());
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/session",
        Some(json!({
            "title": "linked owner",
            "location": {"directory": self_text},
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let project = body.unwrap()["data"]["projectID"]
        .as_str()
        .unwrap()
        .to_owned();

    // `rev-parse --show-toplevel` is the linked worktree itself, not the
    // repository's main tree; refresh must still exclude both.
    refresh(&app, &project).await;
    assert!(
        list_project(&app, &project).await.is_empty(),
        "neither the main tree nor the project's own checkout is inventory"
    );

    let other = root.join(".worktrees").join("other tree");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    let other_text = other.to_string_lossy().into_owned();
    git(
        root,
        &["worktree", "add", "--detach", "--", &other_text, "HEAD"],
    );
    refresh(&app, &project).await;
    assert_eq!(list_project(&app, &project).await, vec![canonical(&other)]);
}

#[tokio::test]
async fn worktree_refresh_non_git_directory_is_400() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let app = router(harness.state.clone());
    let project = project_id(&app).await;

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/worktree/refresh",
        Some(json!({"projectID": project})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "WorktreeError");
}

use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{call, git_available, harness, init_repository};

#[tokio::test]
async fn project_list_patch_and_archive() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/session",
        Some(json!({"title": "project owner"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");

    let (status, body) = call(&app, Method::GET, "/api/project", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let projects = body.unwrap();
    let projects = projects.as_array().expect("bare array");
    assert_eq!(projects.len(), 1, "{projects:?}");
    let project = &projects[0];
    let id = project["id"].as_str().unwrap();
    assert!(id.starts_with("prj_"), "{project:?}");
    assert_eq!(
        project["canonical"],
        json!(
            std::path::absolute(harness.directory.path())
                .expect("absolute directory")
                .to_string_lossy()
        )
    );
    assert!(project["time"]["created"].is_i64());
    assert!(project["time"]["updated"].is_i64());
    assert!(project["time"]["active"].is_i64());
    assert_eq!(project["sandboxes"], json!([]));
    assert!(project.get("name").is_none());
    // No repository marker in the location, so no `vcs`.
    assert!(project.get("vcs").is_none());

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/project/{id}"),
        Some(json!({
            "name": "Renamed",
            "icon": {"url": "https://example.invalid/icon.png"},
            "archived": false,
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated = body.unwrap();
    assert_eq!(updated["name"], "Renamed");
    assert_eq!(updated["icon"]["url"], "https://example.invalid/icon.png");
    assert_eq!(updated["id"], json!(id));

    // Unsupported upstream fields are reported, not silently dropped.
    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/project/{id}"),
        Some(json!({"canonical": "/somewhere/else"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "BadRequestError");

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/project/{id}"),
        Some(json!({"archived": true})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let archived = body.unwrap();
    assert!(archived["time"]["archived"].is_i64(), "{archived:?}");

    let (_, body) = call(&app, Method::GET, "/api/project", None, None).await;
    assert_eq!(body.unwrap(), json!([]));
    let (_, body) = call(&app, Method::GET, "/api/project?archived=true", None, None).await;
    assert_eq!(body.unwrap().as_array().unwrap().len(), 1);

    let (status, body) = call(
        &app,
        Method::PATCH,
        "/api/project/prj_unknown",
        Some(json!({"name": "x"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["_tag"], "ProjectNotFoundError");

    let (status, body) = call(&app, Method::GET, "/api/project?archived=yes", None, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "SchemaError");
}

#[tokio::test]
async fn project_reports_vcs_marker() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    init_repository(harness.directory.path());
    let app = router(harness.state.clone());

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/session",
        Some(json!({"title": "git project"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(&app, Method::GET, "/api/project", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()[0]["vcs"], "git");
}

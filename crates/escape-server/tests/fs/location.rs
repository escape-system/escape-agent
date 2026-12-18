use std::sync::Arc;

use axum::http::StatusCode;
use escape_server::{AppState, router};
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};

use crate::support::{create_dir_link, create_file_symlink, get, harness, json, path_uri};

#[tokio::test]
async fn paths_outside_the_location_are_rejected() {
    let harness = harness();
    let app = router(harness.state);

    let attempts = [
        "/api/fs/read/../secret.txt".to_owned(),
        "/api/fs/read/%2e%2e%2fsecret.txt".to_owned(),
        "/api/fs/read/sub/../../secret.txt".to_owned(),
        "/api/fs/read/%2e%2e/%2e%2e/secret.txt".to_owned(),
        // An absolute path outside the location never escapes the confinement.
        format!("/api/fs/read/{}", path_uri(&harness.outside)),
    ];
    for uri in attempts {
        let (status, _, bytes) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(json(&bytes)["_tag"], "FileNotFoundError", "{uri}");
    }

    // A link that points outside must not escape either. Directory junctions
    // are available on Windows without the symlink privilege.
    let outside_dir = harness.outside.with_file_name("outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(outside_dir.join("secret.txt"), "secret").unwrap();
    let file_link = harness.root.join("escape.txt");
    let dir_link = harness.root.join("escape-dir");
    let mut request = None;
    if create_file_symlink(&harness.outside, &file_link) {
        request = Some("/api/fs/read/escape.txt".to_owned());
    } else if create_dir_link(&outside_dir, &dir_link) {
        request = Some("/api/fs/read/escape-dir/secret.txt".to_owned());
    }
    if let Some(uri) = request {
        let (status, _, bytes) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(json(&bytes)["_tag"], "FileNotFoundError", "{uri}");
    } else {
        eprintln!("skipping link escape assertion: no symlink privilege");
    }
}

#[tokio::test]
async fn location_registers_the_project_it_resolves() {
    let db = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("data.sqlite")).await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        directory.path().to_path_buf(),
    )
    .with_store(Arc::new(store));
    let app = router(state);

    let uri = format!(
        "/api/location?location%5Bdirectory%5D={}",
        directory
            .path()
            .to_string_lossy()
            .replace('\\', "%5C")
            .replace(' ', "%20")
    );
    let (status, _, bytes) = get(&app, &uri).await;
    assert_eq!(status, StatusCode::OK);
    let location = json(&bytes);
    let id = location["project"]["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("prj_"), "unexpected project id: {id}");
    let canonical = location["project"]["canonical"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!canonical.is_empty());

    let (status, _, bytes) = get(&app, "/api/project").await;
    assert_eq!(status, StatusCode::OK);
    let projects = json(&bytes);
    let listed = projects
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["id"].as_str() == Some(id.as_str()))
        .unwrap_or_else(|| panic!("project {id} missing from {projects:?}"));
    assert_eq!(listed["canonical"].as_str(), Some(canonical.as_str()));
    assert_eq!(listed["directory"], location["directory"]);
}

#[tokio::test]
async fn list_and_find_missing_location_is_404() {
    let harness = harness();
    let state = AppState::new(
        harness.state.info().clone(),
        None,
        harness.root.join("does-not-exist"),
    );
    let app = router(state);

    let (status, _, bytes) = get(&app, "/api/fs/list").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json(&bytes)["_tag"], "LocationNotFoundError");

    let (status, _, bytes) = get(&app, "/api/fs/find?query=x").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json(&bytes)["_tag"], "LocationNotFoundError");

    let (status, _, bytes) = get(&app, "/api/fs/read/x.txt").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(json(&bytes)["_tag"], "LocationNotFoundError");
}

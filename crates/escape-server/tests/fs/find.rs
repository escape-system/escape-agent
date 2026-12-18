use axum::http::StatusCode;
use escape_server::router;

use crate::support::{get, harness, json};

#[tokio::test]
async fn find_respects_gitignore_hidden_type_and_limit() {
    let harness = harness();
    let app = router(harness.state);

    let (status, _, bytes) = get(&app, "/api/fs/find?query=nested").await;
    assert_eq!(status, StatusCode::OK);
    let body = json(&bytes);
    assert!(body["location"]["directory"].is_string());
    let entries = body["data"].as_array().unwrap();
    assert_eq!(entries.len(), 5, "{entries:?}");
    for entry in entries {
        assert!(entry["path"].as_str().unwrap().contains("nested"));
    }

    let (status, _, bytes) = get(&app, "/api/fs/find?query=nested&type=file").await;
    assert_eq!(status, StatusCode::OK);
    let entries = json(&bytes)["data"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 4);
    assert!(entries.iter().all(|entry| entry["type"] == "file"));

    let (status, _, bytes) = get(&app, "/api/fs/find?query=nested&type=directory").await;
    assert_eq!(status, StatusCode::OK);
    let entries = json(&bytes)["data"].as_array().unwrap().clone();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "nested_dir");

    // Case-insensitive substring on the relative path.
    let (status, _, bytes) = get(&app, "/api/fs/find?query=NESTED.RS").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json(&bytes)["data"].as_array().unwrap().len(), 1);

    let (status, _, bytes) = get(&app, "/api/fs/find?query=nested&limit=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json(&bytes)["data"].as_array().unwrap().len(), 1);

    // Defaults include gitignored and hidden entries (excluding `.git`).
    for query in ["ignored", "hidden"] {
        let (status, _, bytes) = get(&app, &format!("/api/fs/find?query={query}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !json(&bytes)["data"].as_array().unwrap().is_empty(),
            "default should include {query}"
        );
    }

    // Explicit opt-out filters gitignored and hidden entries.
    for query in ["ignored", "hidden"] {
        let (status, _, bytes) = get(
            &app,
            &format!("/api/fs/find?query={query}&no_ignore=false&hidden=false"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            json(&bytes)["data"].as_array().unwrap().is_empty(),
            "filtered should exclude {query}"
        );
    }

    let (status, _, bytes) = get(&app, "/api/fs/find?query=nested&type=bogus").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json(&bytes)["_tag"], "SchemaError");

    let (status, _, bytes) = get(&app, "/api/fs/find?query=nested&limit=nope").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json(&bytes)["_tag"], "SchemaError");
}

#[tokio::test]
async fn find_paths_are_relative_to_the_location_root() {
    let harness = harness();
    std::fs::create_dir_all(harness.root.join("nested").join("dir")).unwrap();
    std::fs::write(
        harness.root.join("nested").join("dir").join("file.txt"),
        "nested",
    )
    .unwrap();
    let app = router(harness.state);

    let canonical = std::fs::canonicalize(&harness.root).unwrap();
    let root_text = canonical.to_string_lossy().into_owned();

    let (status, _, bytes) = get(&app, "/api/fs/find?query=file.txt&type=file").await;
    assert_eq!(status, StatusCode::OK);
    let body = json(&bytes);
    let entries = body["data"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    for entry in entries {
        let path = entry["path"].as_str().unwrap();
        assert!(!path.starts_with('/'), "absolute path in find: {path}");
        assert!(
            !path.starts_with(&root_text),
            "root-prefixed find path: {path}"
        );
        assert_eq!(path, "nested/dir/file.txt");
        assert_eq!(
            entry["absolute"].as_str().unwrap(),
            canonical
                .join("nested")
                .join("dir")
                .join("file.txt")
                .to_string_lossy()
                .as_ref()
        );
    }
}

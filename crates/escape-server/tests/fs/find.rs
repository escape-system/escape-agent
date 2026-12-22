use axum::http::StatusCode;
use escape_server::router;

use crate::support::{display_path, get, harness, json};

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
        let expected = display_path(&canonical.join("nested").join("dir").join("file.txt"));
        assert_eq!(entry["absolute"].as_str().unwrap(), expected.as_str());
    }
}

#[tokio::test]
async fn find_returns_lexicographically_first_limit_and_skips_protected_secrets() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("project");
    // Create entries in reverse/unsorted directory order so a naive walk that
    // breaks before sorting would return a non-minimal subset.
    for dir in ["zzz", "mmm", "bbb", "aaa", "ccc"] {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("item.txt"), dir).unwrap();
    }
    // Protected secret files that must be skipped even though they sort first
    // or match the query.
    let ssh_dir = root.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::write(ssh_dir.join("id_rsa"), "secret-key").unwrap();
    std::fs::write(root.join("escape.db"), "sqlite-secret").unwrap();
    std::fs::create_dir_all(root.join("000_secret").join(".ssh")).unwrap();
    std::fs::write(
        root.join("000_secret").join(".ssh").join("id_rsa_item.txt"),
        "secret",
    )
    .unwrap();

    let state = escape_server::AppState::new(
        escape_types::ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: escape_types::ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        root,
    );
    let app = router(state);

    let (status, _, bytes) = get(&app, "/api/fs/find?query=item.txt&type=file&limit=2").await;
    assert_eq!(status, StatusCode::OK);
    let paths: Vec<String> = json(&bytes)["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(paths, vec!["aaa/item.txt", "bbb/item.txt"]);

    // Empty query must also return the true lexicographically first entries and
    // exclude protected secret files.
    let (status, _, bytes) = get(&app, "/api/fs/find?query=&type=file&limit=20").await;
    assert_eq!(status, StatusCode::OK);
    let all_paths: Vec<String> = json(&bytes)["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        all_paths,
        vec![
            "aaa/item.txt",
            "bbb/item.txt",
            "ccc/item.txt",
            "mmm/item.txt",
            "zzz/item.txt",
        ]
    );
    assert!(all_paths.iter().all(|p| !p.contains(".ssh")));
    assert!(all_paths.iter().all(|p| p != "escape.db"));
}

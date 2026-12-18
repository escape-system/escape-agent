use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::{Value, json};

use crate::support::{call, git, git_available, harness, init_repository};

#[tokio::test]
async fn vcs_info_init_and_non_repository() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let directory = harness.directory.path();
    let app = router(harness.state.clone());

    // No repository: info says so without erroring.
    let (status, body) = call(&app, Method::GET, "/api/vcs", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    assert_eq!(body["data"]["branch"], json!({}));
    assert!(body["data"].get("provider").is_none());

    let (status, body) = call(&app, Method::GET, "/api/vcs/status", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"], json!([]));
    let (status, body) = call(&app, Method::GET, "/api/vcs/base", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"], Value::Null);

    let (status, _) = call(&app, Method::POST, "/api/vcs/init", None, Some(directory)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = call(&app, Method::POST, "/api/vcs/init", None, Some(directory)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ConflictError");

    let (status, body) = call(&app, Method::GET, "/api/vcs", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert_eq!(body["data"]["provider"], "git");
    let current = git(directory, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    assert_eq!(body["data"]["branch"]["current"], json!(current));
    // An unborn branch has no ref yet, so there is no default branch to report.
    assert!(body["data"]["branch"].get("default").is_none());

    // An unknown provider is rejected before touching the filesystem.
    let other = tempfile::tempdir().unwrap();
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/vcs/init?provider=hg",
        None,
        Some(other.path()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");
}

#[tokio::test]
async fn vcs_status_branch_and_diff() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let directory = harness.directory.path();
    init_repository(directory);
    let app = router(harness.state.clone());

    let current = git(directory, &["symbolic-ref", "--quiet", "--short", "HEAD"]);

    let (status, body) = call(&app, Method::GET, "/api/vcs/branch", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"], json!([current]));

    // Clean working copy.
    let (status, body) = call(&app, Method::GET, "/api/vcs/status", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"], json!([]));

    // The review base on the default branch is the default itself.
    let (status, body) = call(&app, Method::GET, "/api/vcs/base", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    let base = body.unwrap()["data"].clone();
    assert_eq!(base["name"], json!(current));
    assert_eq!(base["source"], "default");
    assert_eq!(base["ref"], json!(format!("refs/heads/{current}")));

    // One modified tracked file and two untracked files (one nested).
    std::fs::write(directory.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(directory.join("c.txt"), "new\n").unwrap();
    std::fs::create_dir_all(directory.join("d")).unwrap();
    std::fs::write(directory.join("d/e.txt"), "q\n").unwrap();

    let (status, body) = call(&app, Method::GET, "/api/vcs/status", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    let entries = body.unwrap()["data"].clone();
    assert_eq!(
        entries,
        json!([
            {"file": "a.txt", "additions": 1, "deletions": 0, "status": "modified"},
            {"file": "c.txt", "additions": 1, "deletions": 0, "status": "added"},
            {"file": "d/e.txt", "additions": 1, "deletions": 0, "status": "added"},
        ])
    );

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=working",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let rows = body.unwrap()["data"].clone();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0]["file"], "a.txt");
    assert_eq!(rows[0]["status"], "modified");
    assert!(
        rows[0]["patch"].as_str().unwrap().contains("+three"),
        "{rows:?}"
    );
    assert_eq!(rows[1]["file"], "c.txt");
    assert_eq!(rows[1]["status"], "added");
    assert!(
        rows[1]["patch"].as_str().unwrap().contains("+new"),
        "{rows:?}"
    );
    assert_eq!(rows[2]["file"], "d/e.txt");

    // Folder mode collapses the untracked directory into one `dir/` entry.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=working&untracked=folders&context=1",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let rows = body.unwrap()["data"].clone();
    let rows = rows.as_array().unwrap();
    assert!(rows.iter().any(|row| row["file"] == "d/"), "{rows:?}");
    assert!(!rows.iter().any(|row| row["file"] == "d/e.txt"), "{rows:?}");

    // Nothing committed since HEAD.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=committed",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"], json!([]));

    // Invalid mode is a schema error.
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=bogus",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.unwrap()["_tag"], "SchemaError");
}

#[tokio::test]
async fn vcs_diff_large_output_does_not_deadlock() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let directory = harness.directory.path();
    git(directory, &["init", "-q"]);
    git(directory, &["config", "user.name", "Test"]);
    git(directory, &["config", "user.email", "test@test.local"]);

    std::fs::write(directory.join("large.txt"), "initial\n").unwrap();
    git(directory, &["add", "large.txt"]);
    git(directory, &["commit", "-m", "init", "-q"]);

    // 2 MB of content to overflow the 1 MB diff cap and 64 KB OS pipe buffer
    let line = "a".repeat(100) + "\n";
    let mut content = String::with_capacity(20_000 * 101);
    for _ in 0..20_000 {
        content.push_str(&line);
    }
    std::fs::write(directory.join("large.txt"), &content).unwrap();

    let app = router(harness.state.clone());
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=working",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let rows = body.unwrap()["data"].clone();
    assert!(rows.is_array());

    // Also verify large UNTRACKED file (> 256 KB MAX_FILE_PATCH_BYTES) does not fail
    std::fs::write(directory.join("untracked_large.txt"), &content).unwrap();
    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=working",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let rows = body.unwrap()["data"].clone();
    assert!(rows.is_array());
}

#[tokio::test]
async fn vcs_diff_before_first_commit() {
    if !git_available() {
        return;
    }
    let harness = harness().await;
    let directory = harness.directory.path();
    git(directory, &["init", "-q"]);
    std::fs::write(directory.join("a.txt"), "hello\n").unwrap();
    let app = router(harness.state.clone());

    let (status, body) = call(&app, Method::GET, "/api/vcs/base", None, Some(directory)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"], Value::Null);

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/vcs/diff?mode=working",
        None,
        Some(directory),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let rows = body.unwrap()["data"].clone();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["file"], "a.txt");
    assert_eq!(rows[0]["status"], "added");
    assert_eq!(rows[0]["additions"], 1);
    assert!(
        rows[0]["patch"].as_str().unwrap().contains("+hello"),
        "{rows:?}"
    );
}

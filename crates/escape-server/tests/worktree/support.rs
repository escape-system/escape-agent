use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use axum::http::{Method, Request, StatusCode};
use escape_server::AppState;
use escape_store::{NewWorktree, Store};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

pub(crate) struct Harness {
    _db: tempfile::TempDir,
    pub(crate) directory: tempfile::TempDir,
    pub(crate) state: AppState,
}

pub(crate) async fn harness() -> Harness {
    let db = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("data.sqlite")).await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let state = state_for(&directory, store);
    Harness {
        _db: db,
        directory,
        state,
    }
}

fn state_for(directory: &tempfile::TempDir, store: Store) -> AppState {
    AppState::new(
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
    .with_store(Arc::new(store))
}

/// Send one request, optionally with a directory header.
pub(crate) async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    directory: Option<&Path>,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(directory) = directory {
        builder = builder.header(
            HeaderName::from_static("x-escape-directory"),
            HeaderValue::from_str(&directory.to_string_lossy()).unwrap(),
        );
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    (status, value)
}

pub(crate) fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("git {args:?} failed to spawn: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

pub(crate) fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Explicit skip: return `false` with a visible note rather than silently
/// letting the test body "pass" when the prerequisite is missing.
pub(crate) fn require_git() -> bool {
    if git_available() {
        return true;
    }
    eprintln!("skipping worktree test: git is not installed");
    false
}

/// Worktree directories as git lists them, canonicalised for comparison.
pub(crate) fn porcelain_directories(repository: &Path) -> Vec<PathBuf> {
    git(repository, &["worktree", "list", "--porcelain"])
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(|path| canonical(path.trim_matches('"')))
        .collect()
}

/// Initialize a repository with one commit containing `a.txt`.
pub(crate) fn init_repository(directory: &Path) {
    git(directory, &["init", "-q"]);
    git(directory, &["config", "user.email", "test@example.invalid"]);
    git(directory, &["config", "user.name", "Test"]);
    std::fs::write(directory.join("a.txt"), "one\ntwo\n").unwrap();
    git(directory, &["add", "."]);
    git(directory, &["commit", "-qm", "init"]);
}

/// Create the project row by creating one session in the location.
pub(crate) async fn project_id(app: &axum::Router) -> String {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/session",
        Some(json!({"title": "worktree owner"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (status, body) = call(app, Method::GET, "/api/project", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let projects = body.unwrap();
    let projects = projects.as_array().expect("bare array");
    assert_eq!(projects.len(), 1, "{projects:?}");
    projects[0]["id"].as_str().unwrap().to_owned()
}

pub(crate) fn canonical(path: impl AsRef<Path>) -> PathBuf {
    std::fs::canonicalize(path.as_ref()).unwrap_or_else(|_| path.as_ref().to_path_buf())
}

pub(crate) fn listed_directories(body: &Value) -> Vec<PathBuf> {
    body.as_array()
        .unwrap_or_else(|| panic!("expected bare array: {body:?}"))
        .iter()
        .map(|row| canonical(row["directory"].as_str().expect("directory")))
        .collect()
}

/// Run refresh and require 204.
pub(crate) async fn refresh(app: &axum::Router, project: &str) {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/worktree/refresh",
        Some(json!({ "projectID": project })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
}

/// The project's saved inventory, canonicalised.
pub(crate) async fn list_project(app: &axum::Router, project: &str) -> Vec<PathBuf> {
    let (status, body) = call(
        app,
        Method::GET,
        &format!("/api/worktree?projectID={project}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    listed_directories(&body.unwrap())
}

/// Persist an inventory row directly, as a pre-fix build would have.
pub(crate) async fn insert_row(store: &Store, project: &str, directory: &str) {
    store
        .create_worktree(NewWorktree {
            id: None,
            project_id: project.to_owned(),
            directory: directory.to_owned(),
            canonical: Some(directory.to_owned()),
            branch: None,
            name: None,
            time_created: None,
            time_updated: None,
        })
        .await
        .unwrap();
}

//! `GET /api/workspace` route contract: absent default envelope, present
//! validated summary, invalid manifest 500 and protected-layer auth.

use std::path::Path;

use axum::http::{Method, StatusCode};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};

use crate::waits_support::call;

fn app_for(directory: &Path, password: Option<&str>) -> axum::Router {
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
        password.map(str::to_owned),
        directory.to_path_buf(),
    )
    .without_web_dist();
    escape_server::router(state)
}

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

fn assert_no_nulls(value: &Value) {
    match value {
        Value::Null => panic!("wire JSON must omit optional fields, found null"),
        Value::Array(items) => items.iter().for_each(assert_no_nulls),
        Value::Object(map) => map.values().for_each(assert_no_nulls),
        _ => {}
    }
}

#[tokio::test]
async fn workspace_route_absent_manifest_returns_default_envelope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let app = app_for(&work, None);
    let (status, body) = call(&app, Method::GET, "/api/workspace", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("workspace body");
    assert_eq!(body["present"], false);
    assert_eq!(body["root"], work.to_string_lossy().as_ref());
    assert_eq!(body["version"], 1);
    assert_eq!(body["repos"], json!([]));
    assert_eq!(body["protectedPaths"], json!([]));
    assert_eq!(body["livePaths"], json!([]));
    assert_eq!(body["services"], json!([]));
    assert_eq!(body["budgets"], json!({}));
    assert!(body.get("manifestPath").is_none());
    assert!(body.get("verification").is_none());
    assert_no_nulls(&body);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn workspace_route_present_manifest_returns_summary_envelope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let work = temp.path().join("project");
    std::fs::create_dir_all(&work).expect("work dir");
    let manifest = r#"{
      // JSONC comment accepted by the loader.
      "version": 1,
      "repos": [{
        "id": "escape",
        "root": ".",
        "languages": ["rust"],
        "verification": [{ "id": "verify-unit", "command": "echo ok", "scope": "root" }],
        "protectedPaths": ["docs/secrets/**"],
        "services": ["api"]
      }],
      "protectedPaths": ["**/*.pem"],
      "livePaths": ["var/lib/escape/**", "web/dist/**"],
      "services": [{
        "id": "api",
        "repoID": "escape",
        "livePath": "var/lib/escape",
        "artifactPath": "target/release/escape",
        "health": { "command": "true", "timeoutMs": 1000, "retries": 2 },
        "restart": { "stop": "true", "start": "true" }
      }],
      "budgets": {
        "diskMinFreeGb": 5,
        "ramMinFreeMb": 512,
        "maxParallelHeavyJobs": 2,
        "maxParallelCargoTargets": 1,
        "targetDir": "target"
      }
    }"#;
    write_manifest(&work, manifest);
    let app = app_for(&work, None);
    let (status, body) = call(&app, Method::GET, "/api/workspace", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("workspace body");
    assert_eq!(body["present"], true);
    assert_eq!(body["root"], work.to_string_lossy().as_ref());
    assert_eq!(body["version"], 1);
    let manifest_path = body["manifestPath"].as_str().expect("manifestPath");
    assert!(
        manifest_path
            .replace('\\', "/")
            .ends_with(".escape-agent/workspace.json"),
        "{manifest_path}"
    );
    assert_eq!(body["repos"][0]["id"], "escape");
    assert_eq!(body["repos"][0]["root"], work.to_string_lossy().as_ref());
    assert_eq!(body["repos"][0]["languages"], json!(["rust"]));
    assert_eq!(body["repos"][0]["verification"][0]["id"], "verify-unit");
    assert_eq!(
        body["repos"][0]["protectedPaths"],
        json!(["docs/secrets/**"])
    );
    assert_eq!(body["repos"][0]["services"], json!(["api"]));
    assert_eq!(body["protectedPaths"], json!(["**/*.pem"]));
    assert_eq!(
        body["livePaths"],
        json!(["var/lib/escape/**", "web/dist/**"])
    );
    assert_eq!(body["services"][0]["id"], "api");
    assert_eq!(body["services"][0]["repoID"], "escape");
    assert_eq!(body["services"][0]["livePath"], "var/lib/escape");
    assert_eq!(body["services"][0]["artifactPath"], "target/release/escape");
    assert_eq!(body["services"][0]["health"]["timeoutMs"], 1000);
    assert_eq!(body["services"][0]["restart"]["stop"], "true");
    assert_eq!(body["budgets"]["diskMinFreeGb"], 5);
    assert_eq!(body["budgets"]["ramMinFreeMb"], 512);
    assert_eq!(body["budgets"]["maxParallelHeavyJobs"], 2);
    assert_eq!(body["budgets"]["maxParallelCargoTargets"], 1);
    assert_eq!(body["budgets"]["targetDir"], "target");
    assert!(body.get("verification").is_none());
    assert_no_nulls(&body);
}

#[tokio::test]
async fn workspace_route_invalid_manifest_returns_structured_500() {
    let temp = tempfile::tempdir().expect("temp dir");
    let work = temp.path().join("broken");
    std::fs::create_dir_all(&work).expect("work dir");
    write_manifest(&work, r#"{ "version": 2 }"#);
    let app = app_for(&work, None);
    let (status, body) = call(&app, Method::GET, "/api/workspace", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body:?}");
    let body = body.expect("error body");
    assert_eq!(body["_tag"], "WorkspaceManifestError");
    let message = body["message"].as_str().expect("message");
    assert!(
        message.contains("unsupported workspace manifest version 2"),
        "{message}"
    );

    // Structural validation failure (duplicate repo ids) is also surfaced.
    write_manifest(
        &work,
        r#"{
          "repos": [
            { "id": "same", "root": "a" },
            { "id": "same", "root": "b" }
          ]
        }"#,
    );
    let (status, body) = call(&app, Method::GET, "/api/workspace", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body:?}");
    let body = body.expect("error body");
    assert_eq!(body["_tag"], "WorkspaceManifestError");
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("duplicate repository id `same`"),
        "{body:?}"
    );
}

#[tokio::test]
async fn workspace_route_is_protected_by_auth() {
    let temp = tempfile::tempdir().expect("temp dir");
    let work = temp.path().join("auth");
    std::fs::create_dir_all(&work).expect("work dir");
    let app = app_for(&work, Some("secret-password"));
    let (status, body) = call(&app, Method::GET, "/api/workspace", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body:?}");
    assert_eq!(body.expect("error")["_tag"], "UnauthorizedError");
}

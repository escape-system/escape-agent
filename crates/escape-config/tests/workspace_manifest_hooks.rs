//! Workspace manifest hooks, health gate defaults and empty defaults
//! (`docs/34-mission-runtime.md` §6.1).

#![allow(clippy::too_many_lines)]

use std::path::Path;

use escape_config::{
    DEFAULT_HEALTH_RETRIES, DEFAULT_HEALTH_TIMEOUT_MS, ServiceHealth, ServiceHooks,
    WorkspaceManifest, WorkspaceService, load_workspace_manifest,
};
use serde_json::json;

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

#[test]
fn service_hooks_accept_restart_flat_shape_and_field_fallbacks() {
    let restart = WorkspaceService {
        id: "api".to_owned(),
        repo_id: "escape".to_owned(),
        live_path: "var/lib/escape".to_owned(),
        restart: Some(ServiceHooks {
            stop: Some("restart-stop".to_owned()),
            start: Some("restart-start".to_owned()),
        }),
        stop: Some("flat-stop".to_owned()),
        start: Some("flat-start".to_owned()),
        ..WorkspaceService::default()
    };
    assert_eq!(
        restart.effective_hooks(),
        ServiceHooks {
            stop: Some("restart-stop".to_owned()),
            start: Some("restart-start".to_owned()),
        },
        "restart hooks win field-wise"
    );

    let mixed = WorkspaceService {
        restart: Some(ServiceHooks {
            stop: Some("restart-stop".to_owned()),
            start: None,
        }),
        ..restart.clone()
    };
    assert_eq!(
        mixed.effective_hooks(),
        ServiceHooks {
            stop: Some("restart-stop".to_owned()),
            start: Some("flat-start".to_owned()),
        },
        "missing restart.start falls back to top-level start"
    );

    let flat = WorkspaceService {
        restart: None,
        stop: Some("flat-stop".to_owned()),
        start: Some("flat-start".to_owned()),
        ..restart
    };
    assert_eq!(
        flat.effective_hooks(),
        ServiceHooks {
            stop: Some("flat-stop".to_owned()),
            start: Some("flat-start".to_owned()),
        }
    );
    let empty = WorkspaceService::default();
    assert_eq!(
        empty.effective_hooks(),
        ServiceHooks {
            stop: None,
            start: None,
        }
    );
}

#[test]
fn restart_and_flat_hooks_parse_from_manifest_and_effective_hooks_normalize() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();
    write_manifest(
        root,
        r#"{
          "version": 1,
          "repos": [{ "id": "repo", "root": "." }],
          "services": [
            {
              "id": "structured",
              "repoID": "repo",
              "livePath": "live/structured",
              "restart": { "stop": "structured-stop", "start": "structured-start" }
            },
            {
              "id": "flat",
              "repoID": "repo",
              "livePath": "live/flat",
              "stop": "flat-stop",
              "start": "flat-start"
            },
            {
              "id": "mixed",
              "repoID": "repo",
              "livePath": "live/mixed",
              "restart": { "stop": "mixed-restart-stop" },
              "stop": "mixed-flat-stop",
              "start": "mixed-flat-start"
            }
          ]
        }"#,
    );
    let manifest = load_workspace_manifest(root).expect("manifest");
    assert_eq!(
        manifest.effective_service_hooks("structured"),
        Some(ServiceHooks {
            stop: Some("structured-stop".to_owned()),
            start: Some("structured-start".to_owned()),
        })
    );
    assert_eq!(
        manifest.effective_service_hooks("flat"),
        Some(ServiceHooks {
            stop: Some("flat-stop".to_owned()),
            start: Some("flat-start".to_owned()),
        })
    );
    assert_eq!(
        manifest.effective_service_hooks("mixed"),
        Some(ServiceHooks {
            stop: Some("mixed-restart-stop".to_owned()),
            start: Some("mixed-flat-start".to_owned()),
        })
    );
    let json = serde_json::to_value(&manifest).expect("summary");
    assert_eq!(json["services"][1]["stop"], "flat-stop");
    assert_eq!(json["services"][1]["start"], "flat-start");
    assert!(json["services"][1].get("restart").is_none());
    assert_eq!(json["services"][2]["restart"]["stop"], "mixed-restart-stop");
    assert_eq!(json["services"][2]["stop"], "mixed-flat-stop");
}

#[test]
fn health_defaults_and_optional_fields() {
    let health = ServiceHealth {
        command: Some("true".to_owned()),
        url: None,
        timeout_ms: None,
        retries: None,
    };
    assert_eq!(health.timeout_ms_or_default(), DEFAULT_HEALTH_TIMEOUT_MS);
    assert_eq!(health.timeout_ms_or_default(), 5_000);
    assert_eq!(health.retries_or_default(), DEFAULT_HEALTH_RETRIES);
    assert_eq!(health.retries_or_default(), 5);
    let json = serde_json::to_value(&health).expect("serialize health");
    assert_eq!(json, json!({ "command": "true" }));
    assert!(!json.to_string().contains("null"));

    let url = ServiceHealth {
        command: None,
        url: Some("http://127.0.0.1:4096/api/info".to_owned()),
        timeout_ms: Some(1),
        retries: Some(0),
    };
    assert_eq!(url.timeout_ms_or_default(), 1);
    assert_eq!(url.retries_or_default(), 0);
    assert_eq!(
        serde_json::to_value(&url).expect("serialize url health"),
        json!({
            "url": "http://127.0.0.1:4096/api/info",
            "timeoutMs": 1,
            "retries": 0
        })
    );
}

#[test]
fn workspace_manifest_default_is_empty_present_false() {
    let manifest = WorkspaceManifest::default();
    assert!(!manifest.present());
    assert_eq!(manifest.version, 1);
    assert_eq!(manifest.manifest_path, None);
    assert_eq!(manifest.manifest_root(), std::path::Path::new(""));
    let json = serde_json::to_value(&manifest).expect("serialize default");
    assert_eq!(json["present"], false);
    assert_eq!(json["version"], 1);
    assert_eq!(json["repos"], json!([]));
    assert_eq!(json["budgets"], json!({}));
}

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_lsp::{LspConfig, LspServerConfig, LspSupervisor, SupervisorOptions};
use escape_server::data::lsp_tools::{LspDiagnosticsTool, LspTool};
use escape_server::router;
use escape_tools::{Tool, ToolContext};
use serde_json::json;

use crate::support::{call, state};

fn supervisor(workspace: &std::path::Path) -> LspSupervisor {
    let config = LspConfig {
        enabled: true,
        install: false,
        max_servers: 2,
        servers: vec![LspServerConfig {
            id: "test-lsp".to_owned(),
            name: "Test LSP".to_owned(),
            command: vec!["definitely-not-spawned-lsp".to_owned()],
            extensions: vec![".rs".to_owned()],
            disabled: false,
            env: std::collections::BTreeMap::new(),
            initialization: None,
        }],
    };
    LspSupervisor::with_options(
        config,
        workspace,
        SupervisorOptions {
            start_sweeper: false,
            ..SupervisorOptions::default()
        },
    )
}

#[tokio::test]
async fn lsp_without_supervisor_is_503() {
    let workspace = tempfile::tempdir().unwrap();
    let app = router(state(workspace.path()));
    let (status, _) = call(&app, Method::GET, "/api/lsp", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = call(&app, Method::GET, "/api/lsp/diagnostics?path=x", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = call(&app, Method::POST, "/api/lsp/reload", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn lsp_reports_configured_servers_cold_and_reloads() {
    let workspace = tempfile::tempdir().unwrap();
    let supervisor = supervisor(workspace.path());
    let app = router(state(workspace.path()).with_lsp(Arc::new(supervisor)));

    let (status, value) = call(&app, Method::GET, "/api/lsp", None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = value.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(
        rows.len(),
        1,
        "only configured servers are listed: {rows:?}"
    );
    assert_eq!(rows[0]["id"], "test-lsp");
    assert_eq!(rows[0]["name"], "Test LSP");
    assert_eq!(rows[0]["status"], "cold");
    let expected = std::fs::canonicalize(workspace.path()).unwrap();
    assert_eq!(
        rows[0]["root"].as_str().unwrap(),
        expected.to_string_lossy()
    );

    let (status, body) = call(&app, Method::POST, "/api/lsp/reload", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none());
}

#[tokio::test]
async fn lsp_diagnostics_validation() {
    let workspace = tempfile::tempdir().unwrap();
    let supervisor = supervisor(workspace.path());
    let app = router(state(workspace.path()).with_lsp(Arc::new(supervisor)));

    let (status, _) = call(&app, Method::GET, "/api/lsp/diagnostics", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &app,
        Method::GET,
        "/api/lsp/diagnostics?path=missing.rs",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let unopened = workspace.path().join("unopened.rs");
    std::fs::write(&unopened, "fn main() {}\n").unwrap();
    let (status, _) = call(
        &app,
        Method::GET,
        "/api/lsp/diagnostics?path=unopened.rs",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("outside.rs");
    std::fs::write(&outside_file, "fn main() {}\n").unwrap();
    let uri = format!(
        "/api/lsp/diagnostics?path={}",
        outside_file.to_string_lossy().replace('\\', "%5C")
    );
    let (status, _) = call(&app, Method::GET, &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn lsp_tool_adapters_expose_upstream_schemas() {
    let workspace = tempfile::tempdir().unwrap();
    let supervisor = Arc::new(supervisor(workspace.path()));
    let lsp = LspTool::new(Arc::clone(&supervisor));
    assert_eq!(lsp.name(), "lsp");
    let schema = lsp.schema();
    assert_eq!(schema["required"], json!(["operation"]));
    assert_eq!(schema["properties"]["line"]["minimum"], 1);
    let operations = schema["properties"]["operation"]["enum"]
        .as_array()
        .unwrap();
    assert!(operations.iter().any(|value| value == "goToDefinition"));

    let diagnostics = LspDiagnosticsTool::new(supervisor);
    assert_eq!(diagnostics.name(), "lsp_diagnostics");
    assert_eq!(diagnostics.schema()["required"], json!(["path"]));

    // Unconfigured / missing-server diagnostics should include an explicit warning
    // rather than silently returning bare `[]`.
    let js_file = workspace.path().join("app.js");
    std::fs::write(&js_file, "const dup = 1;\n").unwrap();
    let diag_out = diagnostics
        .execute(
            &ToolContext {
                session_id: "ses_lsp_missing".to_owned(),
                directory: workspace.path().to_path_buf(),
                cwd: workspace.path().to_path_buf(),
                cancel: None,
                whole_read: false,
            },
            json!({"path": "app.js"}),
        )
        .await
        .expect("diagnostics tool succeeds with note");
    assert!(
        diag_out
            .output
            .as_deref()
            .is_some_and(|t| t.contains("Note: No active LSP server")),
        "{diag_out:?}"
    );
    let state_str = diag_out.metadata.unwrap()["serverState"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        state_str == "not_configured" || state_str == "binary_missing",
        "{state_str}"
    );
}

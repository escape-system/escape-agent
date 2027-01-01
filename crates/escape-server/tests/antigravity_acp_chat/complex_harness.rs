use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use escape_antigravity::acp::{AcpMcpBridgeTarget, AntigravityAcpConfig, AntigravityAcpManager};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, CatalogCell, LlmClient, SharedLlmClient};
use escape_runtime::{Runtime, RuntimeConfig};
use escape_server::data::antigravity_acp::AntigravityAcpTurnHook;
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::Store;
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

use crate::scripts::complex_script;
use crate::support::RejectHttpModel;

pub(crate) struct ComplexHarness {
    _tmp: TempDir,
    pub(crate) repo: PathBuf,
    pub(crate) acp: Arc<AntigravityAcpManager>,
    pub(crate) acp_log: PathBuf,
    pub(crate) bridge_token: String,
    app: Router,
}

impl ComplexHarness {
    pub(crate) async fn start() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo");
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname=\"demo\"\n").expect("cargo");

        let acp_log = tmp.path().join("acp-policy-log.jsonl");
        let fake_bin = tmp.path().join("fake-complex-agy");
        let script = complex_script(&acp_log);
        std::fs::write(&fake_bin, script).expect("write fake complex agy");
        let mut perms = std::fs::metadata(&fake_bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_bin, perms).expect("chmod");

        let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
        cfg.configured_binary = Some(fake_bin);
        cfg.mcp_bridge_exe = Some(repo.join("opencode-dummy"));
        cfg.user_home = Some(tmp.path().to_path_buf());
        let acp = Arc::new(AntigravityAcpManager::new(cfg));
        acp.set_mcp_bridge(AcpMcpBridgeTarget {
            bridge_file: Some(tmp.path().join("bridge.json")),
            server_url: Some("http://127.0.0.1:8788".to_owned()),
            bearer_token: Some("tok_test".to_owned()),
        });
        std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
        std::fs::write(&acp.profile().token_path, "{}").expect("token");

        let store = Arc::new(
            Store::open(&tmp.path().join("db.sqlite"))
                .await
                .expect("db"),
        );
        let config = Arc::new(
            ConfigService::load(
                LoadOptions::new(&repo)
                    .with_env(
                        "ESCAPE_CONFIG",
                        repo.join("missing.json").display().to_string(),
                    )
                    .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
            )
            .expect("config"),
        );
        let mut catalog = Catalog::from_snapshot("{}").expect("empty catalog");
        acp.overlay_catalog(&mut catalog);
        let catalog = Arc::new(catalog);
        let catalog_cell = Arc::new(CatalogCell::from_arc(Arc::clone(&catalog)));

        let info = ServerInfo {
            version: "test".to_owned(),
            pid: 1,
            hostname: None,
            urls: vec![],
            paths: ServerPaths {
                tmp: tmp.path().display().to_string(),
            },
            capabilities: None,
        };
        let base_state = AppState::new(info, Some("secret-pass".to_owned()), repo.clone())
            .with_store(Arc::clone(&store))
            .with_config(Arc::clone(&config))
            .with_catalog(Arc::clone(&catalog))
            .with_antigravity_acp(Arc::clone(&acp));
        let bridge_token = base_state.mcp_bridge_token().to_owned();

        let broker = Arc::new(PermissionBroker::from_state(&base_state));
        let sink = Arc::new(BusSink::from_state(&base_state));
        let runtime = Arc::new(
            Runtime::new_with_model_client(
                RuntimeConfig {
                    store: Arc::clone(&store),
                    config: Arc::clone(&config),
                    catalog: catalog_cell,
                    client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                    tools: Arc::new(ToolRegistry::with_defaults()),
                    sink,
                    permissions: broker.clone(),
                },
                Arc::new(RejectHttpModel),
            )
            .with_harness_turn(Arc::new(AntigravityAcpTurnHook::new(Arc::clone(&acp)))),
        );
        runtime.start().await.expect("runtime start");
        let app = router(
            base_state
                .with_runtime(Arc::clone(&runtime))
                .with_permissions(broker),
        );

        Self {
            _tmp: tmp,
            repo,
            acp,
            acp_log,
            bridge_token,
            app,
        }
    }

    pub(crate) async fn call_auth(
        &self,
        method: Method,
        path: String,
        body: Option<Value>,
        bearer: Option<String>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(tok) = bearer {
            builder = builder.header("authorization", format!("Bearer {tok}"));
        } else {
            let encoded = base64::engine::general_purpose::STANDARD.encode("escape:secret-pass");
            builder = builder.header("authorization", format!("Basic {encoded}"));
        }
        let req = match body {
            Some(json_body) => builder
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&json_body).expect("json")))
                .expect("req"),
            None => builder.body(Body::empty()).expect("req"),
        };
        let resp = self.app.clone().oneshot(req).await.expect("oneshot");
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("bytes");
        let parsed = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, parsed)
    }
}

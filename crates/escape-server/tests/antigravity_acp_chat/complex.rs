use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, CatalogCell, LlmClient, SharedLlmClient};
use escape_runtime::{Runtime, RuntimeConfig};
use escape_server::data::antigravity_acp::AntigravityAcpTurnHook;
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::Store;
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::scripts::complex_script;
use crate::support::RejectHttpModel;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn complex_l4_acp_enforces_orchestration_only_resets_on_flag_change_and_bridges_mcp() {
    include!("split_complex_01.rs")
}

include!("split_complex_02.rs");

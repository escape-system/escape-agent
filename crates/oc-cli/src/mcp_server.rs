//! Deterministic stdio MCP server (`opencode mcp`) backed by `rmcp`.
//!
//! Implements the Road C inverted-control pattern (`docs/30-tos-safe-harness.md`):
//! human-driven IDE or official desktop sessions connect to this server over
//! stdio rather than letting an autonomous loop drive consumer binaries.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::Context;
use oc_tools::sandbox::{ShellSandboxMode, pre_tool_use_secret_guard, redact_sensitive_output};
use oc_tools::shell::{ShellRunConfig, with_shell_config};
use oc_tools::{ToolContext, ToolRegistry};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer, serve_server};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cli::McpOptions;

const READ_ONLY_TOOLS: &[&str] = &["read", "glob", "grep", "code_intel"];
const READ_WRITE_TOOLS: &[&str] = &[
    "read",
    "glob",
    "grep",
    "code_intel",
    "edit",
    "patch",
    "symbol_edit",
    "write",
    "shell",
];

#[derive(Debug, Deserialize)]
struct BridgeDescriptorFile {
    url: String,
    #[serde(default)]
    token: Option<String>,
}

#[derive(Clone, Debug)]
struct RuntimeBridgeClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
    session_id: String,
    direct_tools: bool,
}

impl RuntimeBridgeClient {
    fn from_options(opts: &McpOptions) -> anyhow::Result<Option<Self>> {
        let env_url = std::env::var("OPENCODE_MCP_BRIDGE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_token = std::env::var("OPENCODE_MCP_BRIDGE_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty());

        let (base_url, token) = if let Some(path) = &opts.bridge_file {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("read MCP bridge file {}", path.display()))?;
            let parsed: BridgeDescriptorFile = serde_json::from_str(&raw)
                .with_context(|| format!("parse MCP bridge file {}", path.display()))?;
            let url = parsed.url.trim().trim_end_matches('/').to_owned();
            let tok = parsed.token.filter(|v| !v.trim().is_empty()).or(env_token);
            (url, tok)
        } else if let Some(url) = opts.server_url.as_ref().or(env_url.as_ref()) {
            (url.trim().trim_end_matches('/').to_owned(), env_token)
        } else {
            return Ok(None);
        };

        if base_url.is_empty() {
            anyhow::bail!("MCP bridge URL must not be empty");
        }
        let session_id = opts
            .session
            .clone()
            .or_else(|| std::env::var("OPENCODE_SESSION_ID").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .context(
                "--session (or OPENCODE_SESSION_ID) is required when MCP runtime bridge is enabled",
            )?;

        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(600))
            .build()
            .context("build MCP bridge HTTP client")?;
        Ok(Some(Self {
            http,
            base_url,
            token,
            session_id,
            direct_tools: !opts.no_direct_tools && !opts.read_only,
        }))
    }

    async fn fetch_tools(&self) -> Result<Vec<Tool>, String> {
        let url = format!("{}/api/experimental/mcp/tools", self.base_url);
        let mut req = self.http.get(&url).query(&[
            ("sessionID", self.session_id.as_str()),
            (
                "directTools",
                if self.direct_tools { "true" } else { "false" },
            ),
        ]);
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| format!("bridge request to {url} failed: {err}"))?;
        let status = resp.status();
        let body: Value = resp
            .json()
            .await
            .map_err(|err| format!("decode bridge tools response: {err}"))?;
        if !status.is_success() {
            return Err(format!("bridge tools HTTP {status}: {body}"));
        }
        let items = body
            .pointer("/data/tools")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("missing data.tools in bridge response: {body}"))?;
        Ok(items
            .iter()
            .filter_map(|item| {
                let name = item.get("name").and_then(Value::as_str)?.to_owned();
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let schema_obj: JsonObject = item
                    .get("parameters")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let annotations = bridge_tool_annotations(&name);
                Some(
                    Tool::new(name, description, Arc::new(schema_obj))
                        .with_annotations(annotations),
                )
            })
            .collect())
    }

    async fn call_tool(
        &self,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(reason) = pre_tool_use_secret_guard(name, &args) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]));
        }
        let url = format!("{}/api/experimental/mcp/tools/call", self.base_url);
        let payload = json!({
            "sessionID": self.session_id,
            "directTools": self.direct_tools,
            "name": name,
            "arguments": Value::Object(args),
        });
        let mut req = self.http.post(&url).json(&payload);
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        let resp = req.send().await.map_err(|err| {
            McpError::internal_error(format!("bridge request failed: {err}"), None)
        })?;
        let status = resp.status();
        let body: Value = resp.json().await.map_err(|err| {
            McpError::internal_error(format!("decode bridge response: {err}"), None)
        })?;
        if !status.is_success() {
            return Err(McpError::internal_error(
                format!("bridge tool call HTTP {status}: {body}"),
                None,
            ));
        }
        let data = body
            .get("data")
            .ok_or_else(|| McpError::internal_error("missing data in bridge response", None))?;
        let is_error = data
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let raw_output = data
            .get("output")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| data.get("content").map(ToString::to_string))
            .unwrap_or_else(|| "ok".to_owned());
        let scrubbed = redact_sensitive_output(&raw_output).unwrap_or(raw_output);
        if is_error {
            Ok(CallToolResult::error(vec![ContentBlock::text(scrubbed)]))
        } else {
            Ok(CallToolResult::success(vec![ContentBlock::text(scrubbed)]))
        }
    }
}

fn bridge_tool_annotations(name: &str) -> ToolAnnotations {
    let is_read_only = matches!(
        name,
        "roster"
            | "digest"
            | "key_health"
            | "goal_status"
            | "box_list"
            | "box_read"
            | "box_search"
            | "skill"
            | "skill_lint"
    );
    let destructive = matches!(name, "box_delete" | "shell");
    ToolAnnotations::new()
        .read_only(is_read_only)
        .destructive(destructive)
        .idempotent(is_read_only)
        .open_world(false)
}

/// Filtered, workspace-confined stdio MCP server backed by [`ToolRegistry`].
#[derive(Clone, Debug)]
pub(crate) struct OpencodeMcpServer {
    workspace_root: PathBuf,
    workspace_canonical: PathBuf,
    registry: Arc<ToolRegistry>,
    read_only: bool,
    no_direct_tools: bool,
    sandbox_mode: ShellSandboxMode,
    bridge: Option<Arc<RuntimeBridgeClient>>,
    bridge_tools_cache: Arc<RwLock<Vec<Tool>>>,
}

impl OpencodeMcpServer {
    /// Construct a new server confined to `workspace_root`.
    #[cfg(test)]
    pub(crate) fn new(
        workspace_root: PathBuf,
        read_only: bool,
        sandbox_mode: ShellSandboxMode,
    ) -> Self {
        Self::with_options(workspace_root, read_only, false, sandbox_mode, None)
    }

    fn with_options(
        workspace_root: PathBuf,
        read_only: bool,
        no_direct_tools: bool,
        sandbox_mode: ShellSandboxMode,
        bridge: Option<RuntimeBridgeClient>,
    ) -> Self {
        let workspace_canonical = std::fs::canonicalize(&workspace_root)
            .unwrap_or_else(|_| lexical_normalize(&workspace_root));
        let mut filtered = ToolRegistry::new();
        if !no_direct_tools {
            let allowed: BTreeSet<&str> = if read_only {
                READ_ONLY_TOOLS.iter().copied().collect()
            } else {
                READ_WRITE_TOOLS.iter().copied().collect()
            };
            let defaults = ToolRegistry::with_defaults();
            for name in defaults.names() {
                if allowed.contains(name)
                    && let Some(tool) = defaults.get(name)
                {
                    filtered.register(Arc::clone(tool));
                }
            }
        }
        Self {
            workspace_root,
            workspace_canonical,
            registry: Arc::new(filtered),
            read_only,
            no_direct_tools,
            sandbox_mode,
            bridge: bridge.map(Arc::new),
            bridge_tools_cache: Arc::new(RwLock::new(Vec::new())),
        }
    }

    async fn warm_bridge_tools(&self) {
        if let Some(bridge) = &self.bridge {
            match bridge.fetch_tools().await {
                Ok(tools) => {
                    *self
                        .bridge_tools_cache
                        .write()
                        .expect("mcp bridge cache lock") = tools;
                }
                Err(error) => {
                    tracing::warn!(%error, "initial MCP bridge tool discovery failed");
                }
            }
        }
    }

    fn local_mcp_tools(&self) -> Vec<Tool> {
        self.registry
            .definitions()
            .into_iter()
            .map(|def| {
                let schema_obj: JsonObject = def
                    .parameters
                    .as_object()
                    .cloned()
                    .unwrap_or_else(JsonObject::new);
                let is_read_only = READ_ONLY_TOOLS.contains(&def.name.as_str());
                let annotations = ToolAnnotations::new()
                    .read_only(is_read_only)
                    .destructive(!is_read_only)
                    .idempotent(is_read_only)
                    .open_world(false);
                Tool::new(def.name, def.description, Arc::new(schema_obj))
                    .with_annotations(annotations)
            })
            .collect()
    }

    fn merge_tools(&self, bridged: Vec<Tool>) -> Vec<Tool> {
        if bridged.is_empty() {
            return self.local_mcp_tools();
        }
        let bridged_names: BTreeSet<String> = bridged.iter().map(|t| t.name.to_string()).collect();
        let mut combined: Vec<Tool> = self
            .local_mcp_tools()
            .into_iter()
            .filter(|t| !bridged_names.contains(t.name.as_ref()))
            .collect();
        combined.extend(bridged);
        combined.sort_by(|a, b| a.name.cmp(&b.name));
        combined
    }

    fn mcp_tools(&self) -> Vec<Tool> {
        let cached = self
            .bridge_tools_cache
            .read()
            .expect("mcp bridge cache lock")
            .clone();
        self.merge_tools(cached)
    }

    async fn list_tools_live(&self) -> Result<Vec<Tool>, McpError> {
        let Some(bridge) = &self.bridge else {
            return Ok(self.local_mcp_tools());
        };
        match bridge.fetch_tools().await {
            Ok(tools) => {
                self.bridge_tools_cache
                    .write()
                    .expect("mcp bridge cache lock")
                    .clone_from(&tools);
                Ok(self.merge_tools(tools))
            }
            Err(err) => {
                let cached = self
                    .bridge_tools_cache
                    .read()
                    .expect("mcp bridge cache lock")
                    .clone();
                if cached.is_empty() {
                    Err(McpError::internal_error(err, None))
                } else {
                    Ok(self.merge_tools(cached))
                }
            }
        }
    }

    async fn execute_tool(
        &self,
        name: &str,
        args: Map<String, Value>,
    ) -> Result<CallToolResult, McpError> {
        let Some(tool) = self.registry.get(name).cloned() else {
            return Err(McpError::invalid_params(
                format!("tool `{name}` is not enabled in this MCP session"),
                None,
            ));
        };

        if let Err(reason) = pre_tool_use_secret_guard(name, &args) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]));
        }

        if let Err(reason) = self.validate_workspace_args(name, &args) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(reason)]));
        }

        let ctx = ToolContext {
            session_id: "mcp_stdio".to_owned(),
            directory: self.workspace_root.clone(),
            cwd: self.workspace_root.clone(),
            cancel: None,
            whole_read: false,
        };
        let shell_cfg = ShellRunConfig {
            sandbox: self.sandbox_mode,
            scrub_secrets: true,
            ..Default::default()
        };

        let result = with_shell_config(shell_cfg, tool.execute(&ctx, Value::Object(args))).await;
        match result {
            Ok(out) => {
                let text = out.output.unwrap_or_else(|| {
                    out.content
                        .map_or_else(|| "ok".to_owned(), |value| value.to_string())
                });
                let scrubbed = redact_sensitive_output(&text).unwrap_or(text);
                Ok(CallToolResult::success(vec![ContentBlock::text(scrubbed)]))
            }
            Err(err) => {
                let scrubbed = redact_sensitive_output(&err.message).unwrap_or(err.message);
                Ok(CallToolResult::error(vec![ContentBlock::text(scrubbed)]))
            }
        }
    }

    fn validate_workspace_args(&self, tool: &str, args: &Map<String, Value>) -> Result<(), String> {
        for field in ["path", "workdir"] {
            if let Some(raw) = args.get(field).and_then(Value::as_str)
                && !raw.trim().is_empty()
            {
                self.ensure_inside_workspace(raw, tool, field)?;
            }
        }
        if tool == "patch"
            && let Some(patch_text) = args.get("patchText").and_then(Value::as_str)
        {
            for line in patch_text.lines() {
                for prefix in [
                    "*** Update File: ",
                    "*** Add File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ] {
                    if let Some(target) = line.strip_prefix(prefix) {
                        self.ensure_inside_workspace(target.trim(), tool, "patchText")?;
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_inside_workspace(&self, raw: &str, tool: &str, field: &str) -> Result<(), String> {
        let joined = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            self.workspace_root.join(raw)
        };
        let resolved = resolve_with_existing_ancestor(&joined);
        if resolved.starts_with(&self.workspace_canonical) {
            Ok(())
        } else {
            Err(format!(
                "Blocked by MCP workspace confinement: `{tool}` `{field}` path resolves outside workspace root `{}`.",
                self.workspace_canonical.display()
            ))
        }
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_with_existing_ancestor(path: &Path) -> PathBuf {
    let normalized = lexical_normalize(path);
    let mut prefix = normalized.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !prefix.exists() {
        let Some(name) = prefix.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = prefix.parent() else {
            break;
        };
        prefix = parent;
    }
    let mut resolved = std::fs::canonicalize(prefix).unwrap_or_else(|_| prefix.to_path_buf());
    for component in tail.into_iter().rev() {
        resolved.push(component);
    }
    resolved
}

impl ServerHandler for OpencodeMcpServer {
    fn get_info(&self) -> ServerConfig {
        let mode = if self.no_direct_tools {
            "orchestration-only"
        } else if self.read_only {
            "read-only"
        } else {
            "read-write (sandboxed)"
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "escape-agent",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(format!(
                "Escape Agent workspace and runtime tools over stdio MCP ({mode}, workspace: {}). \
                 Prefer `code_intel` (`recommend`, `git`, `pack_task`, `recall`, `overview`, `pattern`, `symbol`, `impact`, `safe_delete`, `pr_context`, `plan_lanes`, `verify`) before broad greps or full-file reads, and prefer `symbol_edit` (`preview`, `replace`, `plan`) for symbol-anchored edits when write access is active.",
                self.workspace_root.display()
            ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = self.list_tools_live().await?;
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.mcp_tools()
            .into_iter()
            .find(|tool| tool.name.as_ref() == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        let args = request.arguments.unwrap_or_default();
        if let Some(bridge) = &self.bridge {
            let cached_bridge = self
                .bridge_tools_cache
                .read()
                .expect("mcp bridge cache lock")
                .iter()
                .any(|tool| tool.name.as_ref() == name);
            let local_has = self.registry.contains(name);
            if cached_bridge || !local_has {
                return bridge
                    .call_tool(name, args)
                    .await
                    .map(CallToolResponse::from);
            }
        }
        self.execute_tool(name, args)
            .await
            .map(CallToolResponse::from)
    }
}

/// Serve workspace tools over stdio MCP until the host closes the transport.
pub(crate) async fn run_mcp(opts: McpOptions) -> anyhow::Result<()> {
    let sandbox_mode = ShellSandboxMode::from_config_str(&opts.sandbox).with_context(|| {
        format!(
            "invalid --sandbox value {:?}; expected auto, bwrap, no-net, or off",
            opts.sandbox
        )
    })?;
    let bridge = RuntimeBridgeClient::from_options(&opts)?;
    let directory = match opts.directory {
        Some(dir) => dir,
        None => std::env::current_dir().context("resolve current directory")?,
    };
    let server = OpencodeMcpServer::with_options(
        directory,
        opts.read_only,
        opts.no_direct_tools,
        sandbox_mode,
        bridge,
    );
    server.warm_bridge_tools().await;
    let running = serve_server(server, rmcp::transport::stdio())
        .await
        .context("initialize MCP stdio server")?;
    running
        .waiting()
        .await
        .context("wait on MCP stdio server shutdown")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_mode_exposes_only_safe_inspection_tools() {
        let dir = tempfile::tempdir().unwrap();
        let server = OpencodeMcpServer::new(dir.path().to_path_buf(), true, ShellSandboxMode::Auto);
        let names: Vec<String> = server
            .mcp_tools()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect();
        assert_eq!(names, vec!["code_intel", "glob", "grep", "read"]);
        assert!(server.get_tool("write").is_none());
        assert!(server.get_tool("shell").is_none());
        assert!(server.get_tool("key_health").is_none());
    }

    #[tokio::test]
    async fn mcp_read_executes_inside_workspace_blocks_escapes_and_redacts_secrets() {
        let ws = tempfile::tempdir().unwrap();
        let secret_file = ws.path().join("notes.txt");
        std::fs::write(
            &secret_file,
            "ok line\ntoken=AIzaSyDummySecretValueForMcpRedactionTest123\n",
        )
        .unwrap();

        let server = OpencodeMcpServer::new(ws.path().to_path_buf(), true, ShellSandboxMode::Auto);

        let mut args = Map::new();
        args.insert("path".to_owned(), Value::String("notes.txt".to_owned()));
        let res = server.execute_tool("read", args).await.expect("read ok");
        assert_eq!(res.is_error, Some(false));
        let json = serde_json::to_string(&res.content).unwrap();
        assert!(json.contains("ok line"));
        assert!(!json.contains("AIzaSyDummy"));
        assert!(json.contains("[REDACTED_SECRET]"));

        // Path escape outside workspace is rejected cleanly.
        let mut escape = Map::new();
        escape.insert(
            "path".to_owned(),
            Value::String("../../etc/passwd".to_owned()),
        );
        let blocked = server
            .execute_tool("read", escape)
            .await
            .expect("tool error");
        assert_eq!(blocked.is_error, Some(true));

        // Write tools are invalid_params in --read-only mode.
        let denied = server.execute_tool("write", Map::new()).await;
        assert!(denied.is_err());
    }

    #[test]
    fn no_direct_tools_removes_all_local_workspace_tools() {
        let dir = tempfile::tempdir().unwrap();
        let server = OpencodeMcpServer::with_options(
            dir.path().to_path_buf(),
            false,
            true,
            ShellSandboxMode::Auto,
            None,
        );
        assert!(server.mcp_tools().is_empty());
        assert!(server.get_tool("read").is_none());
        assert!(server.get_tool("shell").is_none());
    }

    #[tokio::test]
    async fn runtime_bridge_client_lists_and_calls_tools_with_redaction() {
        use axum::extract::Query;
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::{get, post};

        let ws = tempfile::tempdir().unwrap();
        let bridge_file = ws.path().join("bridge.json");

        let app = axum::Router::new()
            .route(
                "/api/experimental/mcp/tools",
                get(|headers: HeaderMap, Query(q): Query<std::collections::BTreeMap<String, String>>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != "Bearer br_secret_123" {
                        return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": "unauth" })));
                    }
                    assert_eq!(q.get("sessionID").map(String::as_str), Some("ses_test_1"));
                    assert_eq!(q.get("directTools").map(String::as_str), Some("false"));
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "data": {
                                "tools": [{
                                    "name": "subagent",
                                    "description": "Delegate to organizer or worker",
                                    "parameters": { "type": "object" }
                                }]
                            }
                        })),
                    )
                }),
            )
            .route(
                "/api/experimental/mcp/tools/call",
                post(|axum::Json(body): axum::Json<Value>| async move {
                    assert_eq!(body["sessionID"], "ses_test_1");
                    assert_eq!(body["directTools"], false);
                    assert_eq!(body["name"], "subagent");
                    assert_eq!(body["arguments"]["agent"], "organizer");
                    axum::Json(json!({
                        "data": {
                            "isError": false,
                            "output": "spawned organizer key=AIzaSyDummySecretValueForMcpRedactionTest123"
                        }
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        std::fs::write(
            &bridge_file,
            serde_json::to_string(&json!({
                "url": format!("http://127.0.0.1:{port}"),
                "token": "br_secret_123"
            }))
            .unwrap(),
        )
        .unwrap();

        let opts = McpOptions {
            directory: Some(ws.path().to_path_buf()),
            read_only: false,
            no_direct_tools: true,
            session: Some("ses_test_1".to_owned()),
            bridge_file: Some(bridge_file),
            server_url: None,
            sandbox: "off".to_owned(),
        };
        let bridge = RuntimeBridgeClient::from_options(&opts)
            .expect("resolve bridge")
            .expect("some bridge");
        let server = OpencodeMcpServer::with_options(
            ws.path().to_path_buf(),
            false,
            true,
            ShellSandboxMode::Off,
            Some(bridge),
        );
        let tools = server.list_tools_live().await.expect("list live");
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(names, vec!["subagent"]);

        let res = server
            .bridge
            .as_ref()
            .unwrap()
            .call_tool(
                "subagent",
                serde_json::from_value(json!({ "agent": "organizer" })).unwrap(),
            )
            .await
            .expect("call ok");
        assert_eq!(res.is_error, Some(false));
        let rendered = serde_json::to_string(&res.content).unwrap();
        assert!(rendered.contains("spawned organizer"));
        assert!(!rendered.contains("AIzaSyDummy"));
        assert!(rendered.contains("[REDACTED_SECRET]"));
    }

    #[tokio::test]
    async fn runtime_bridge_client_blocks_protected_secrets_before_http() {
        let ws = tempfile::tempdir().unwrap();
        let opts = McpOptions {
            directory: Some(ws.path().to_path_buf()),
            read_only: false,
            no_direct_tools: true,
            session: Some("ses_test_guard".to_owned()),
            bridge_file: None,
            server_url: Some("http://127.0.0.1:9".to_owned()),
            sandbox: "off".to_owned(),
        };
        let bridge = RuntimeBridgeClient::from_options(&opts)
            .expect("resolve bridge")
            .expect("some bridge");
        let blocked = bridge
            .call_tool(
                "read",
                serde_json::from_value(json!({ "path": "/home/user/.ssh/id_rsa" })).unwrap(),
            )
            .await
            .expect("guard returns tool error");
        assert_eq!(blocked.is_error, Some(true));
        let blocked_msg = serde_json::to_string(&blocked.content).unwrap();
        assert!(
            blocked_msg.contains("protected") || blocked_msg.contains("secret"),
            "expected secret guard refusal: {blocked_msg}"
        );
    }
}

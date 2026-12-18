//! [`OpencodeMcpServer`]: tool registry filtering, local/bridged tool listing,
//! workspace-confined execution and the `rmcp` [`ServerHandler`] implementation.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use escape_tools::sandbox::{ShellSandboxMode, pre_tool_use_secret_guard, redact_sensitive_output};
use escape_tools::shell::{ShellRunConfig, with_shell_config};
use escape_tools::{ToolContext, ToolRegistry};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler};
use serde_json::{Map, Value};

use super::bridge::RuntimeBridgeClient;
use super::workspace::lexical_normalize;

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

/// Filtered, workspace-confined stdio MCP server backed by [`ToolRegistry`].
#[derive(Clone, Debug)]
pub(crate) struct OpencodeMcpServer {
    pub(super) workspace_root: PathBuf,
    pub(super) workspace_canonical: PathBuf,
    registry: Arc<ToolRegistry>,
    read_only: bool,
    no_direct_tools: bool,
    sandbox_mode: ShellSandboxMode,
    pub(super) bridge: Option<Arc<RuntimeBridgeClient>>,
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

    pub(super) fn with_options(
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

    pub(super) async fn warm_bridge_tools(&self) {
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

    pub(super) fn mcp_tools(&self) -> Vec<Tool> {
        let cached = self
            .bridge_tools_cache
            .read()
            .expect("mcp bridge cache lock")
            .clone();
        self.merge_tools(cached)
    }

    pub(super) async fn list_tools_live(&self) -> Result<Vec<Tool>, McpError> {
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

    pub(super) async fn execute_tool(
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

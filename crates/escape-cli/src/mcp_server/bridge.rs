//! Runtime bridge client: forwards `escape-agent mcp` tool calls to `escape-agent serve`
//! over HTTP when a bridge descriptor file or server URL is configured.

use std::sync::Arc;

use anyhow::Context;
use escape_tools::sandbox::{pre_tool_use_secret_guard, redact_sensitive_output};
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::cli::McpOptions;

#[derive(Debug, Deserialize)]
struct BridgeDescriptorFile {
    url: String,
    #[serde(default)]
    token: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct RuntimeBridgeClient {
    http: reqwest::Client,
    base_url: String,
    token: Option<String>,
    session_id: String,
    direct_tools: bool,
}

impl RuntimeBridgeClient {
    pub(super) fn from_options(opts: &McpOptions) -> anyhow::Result<Option<Self>> {
        let env_url = std::env::var("ESCAPE_MCP_BRIDGE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let env_token = std::env::var("ESCAPE_MCP_BRIDGE_TOKEN")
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
            .or_else(|| std::env::var("ESCAPE_SESSION_ID").ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .context(
                "--session (or ESCAPE_SESSION_ID) is required when MCP runtime bridge is enabled",
            )?;

        let http = reqwest::Client::builder()
            // Exceeds `roster(wait_seconds=900)` so long coordinator waits never
            // self-timeout at the MCP bridge boundary.
            .timeout(std::time::Duration::from_secs(1_200))
            .build()
            .context("build MCP bridge HTTP client")?;
        Ok(Some(Self {
            http,
            base_url,
            token,
            session_id,
            // Bridge-only mode (`--no-direct-tools`) empties the local stdio
            // registry so the runtime HTTP bridge serves the session's allowed
            // tools directly (`directTools = true` on the wire). `--read-only`
            // keeps the legacy orchestration-only bridge surface while local
            // read-only tools stay in this stdio process.
            direct_tools: !opts.read_only,
        }))
    }

    pub(super) async fn fetch_tools(&self) -> Result<Vec<Tool>, String> {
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

    pub(super) async fn call_tool(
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
        "read"
            | "glob"
            | "grep"
            | "code_intel"
            | "lsp"
            | "roster"
            | "digest"
            | "key_health"
            | "goal_status"
            | "box_list"
            | "box_read"
            | "box_search"
            | "skill"
            | "skill_lint"
    );
    let destructive = matches!(
        name,
        "box_delete" | "shell" | "write" | "edit" | "patch" | "symbol_edit"
    );
    ToolAnnotations::new()
        .read_only(is_read_only)
        .destructive(destructive)
        .idempotent(is_read_only)
        .open_world(false)
}

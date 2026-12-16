//! Scenario tests for the MCP, LSP and plugin status/control routes.

#[path = "mcp_lsp_plugin/lsp.rs"]
mod lsp;
#[cfg(unix)]
#[path = "mcp_lsp_plugin/lsp_bridge.rs"]
mod lsp_bridge;
#[path = "mcp_lsp_plugin/mcp.rs"]
mod mcp;
#[path = "mcp_lsp_plugin/mcp_remote.rs"]
mod mcp_remote;
#[path = "mcp_lsp_plugin/plugin.rs"]
mod plugin;
#[path = "mcp_lsp_plugin/support.rs"]
mod support;

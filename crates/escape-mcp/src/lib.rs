//! MCP client for escape-agent.
//!
//! Implements the JSON-RPC core, stdio and streamable-HTTP transports, the
//! client lifecycle (initialize, catalogs, tools, resources, prompts, ping,
//! shutdown), tool name/schema/result mapping, and the OAuth building blocks.
//!
//! See `docs/09-mcp.md`. WebSocket "attached" transports are hosted by the
//! caller: feed frames into a [`transport::Transport`] implementation and use
//! [`client::McpClient::connect_transport`].

pub mod client;
pub mod config;
pub mod error;
pub mod oauth;
pub mod protocol;
pub mod tool;
pub mod transport;

pub use client::{
    ClientInfo, ClientOptions, ElicitationHandler, McpChange, McpClient, McpServerInfo, McpStatus,
    McpStatusEvent, ServerInfo,
};
pub use config::{
    DEFAULT_CATALOG_MS, DEFAULT_EXECUTION_MS, DEFAULT_STARTUP_MS, LEGACY_PROTOCOL_VERSION,
    LocalConfig, MODERN_PROTOCOL_VERSION, McpConfig, McpServerConfig, OAuthConfig, OAuthSetting,
    Protocol, RemoteConfig, TimeoutConfig, expand_placeholders,
};
pub use error::{McpError, McpResult, RpcError};
pub use tool::{
    MAX_RESULT_MEDIA_BYTES, MAX_RESULT_TEXT_BYTES, McpContent, McpTool, McpToolOutput,
    TaggedContract, collapse_const_unions, effective_name, has_unicode_tags, map_call_result,
    namespace, normalize_input_schema, patch_expectation, sanitize, sanitize_tool_definition,
    sanitize_tool_definitions, strip_expectation, strip_unicode_tags,
};

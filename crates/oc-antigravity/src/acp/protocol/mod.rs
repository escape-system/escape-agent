//! Agent Client Protocol (ACP) wire types for the Rust client.
//!
//! Shapes follow the official specification at `agentclientprotocol.com`
//! (protocol version 1): JSON-RPC 2.0 envelopes, newline-delimited stdio
//! framing, camelCase object keys and `snake_case` discriminator values. Unknown
//! enum strings are preserved rather than rejected, so a newer agent never
//! breaks the client.

mod capabilities;
mod rpc;
mod session_types;
mod updates;

#[cfg(test)]
mod tests;

pub use capabilities::{
    AgentAuthCapabilities, AgentCapabilities, AuthMethod, ClientAuthCapabilities,
    ClientCapabilities, ContentBlock, EmbeddedResource, FsCapabilities, Implementation,
    InitializeParams, InitializeResponse, McpCapabilities, PromptCapabilities, SessionCapabilities,
};
pub use rpc::{
    Incoming, NewlineDecoder, Notification, Request, RequestId, Response, RpcErrorObject,
};
pub use session_types::{
    AuthenticateParams, CancelParams, PromptParams, PromptResponse, SessionIdParams,
    SessionInfoEntry, SessionListParams, SessionListResponse, SessionNewResponse,
    SessionSetModeParams, SessionSetupParams,
};
pub use updates::{
    ContentChunk, PermissionOption, RequestPermissionOutcome, RequestPermissionParams,
    RequestPermissionResult, SessionUpdate, SessionUpdateNotification, ToolCall, ToolCallLocation,
    ToolCallStatus, ToolCallUpdate, UsageCost, UsageUpdate,
};

/// ACP protocol major version implemented by this client.
pub const PROTOCOL_VERSION: u32 = 1;
/// Honest client name sent in `initialize.clientInfo`.
pub const CLIENT_NAME: &str = "escape-agent";
/// Human-readable client title.
pub const CLIENT_TITLE: &str = "Escape Agent";
/// Client version, taken from the crate manifest.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// JSON-RPC protocol literal.
pub const JSONRPC_VERSION: &str = "2.0";
/// Maximum bytes in one stdio frame.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// JSON-RPC and ACP error codes.
pub mod codes {
    /// The message is not valid JSON.
    pub const PARSE_ERROR: i64 = -32700;
    /// The message is not a valid request object.
    pub const INVALID_REQUEST: i64 = -32600;
    /// The receiver does not implement the method.
    pub const METHOD_NOT_FOUND: i64 = -32601;
    /// Parameters are malformed or unsupported.
    pub const INVALID_PARAMS: i64 = -32602;
    /// The receiver failed unexpectedly.
    pub const INTERNAL_ERROR: i64 = -32603;
    /// The request was cancelled.
    pub const CANCELLED: i64 = -32800;
    /// Authentication is required first.
    pub const AUTH_REQUIRED: i64 = -32000;
    /// A referenced session or file does not exist.
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
}

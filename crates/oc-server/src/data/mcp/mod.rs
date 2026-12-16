//! `/api/mcp` status, catalogs and manual lifecycle routes.
//!
//! The manager owns the configured server map and one client slot per server.
//! Nothing connects at startup: a server stays `disconnected` (or `disabled`
//! when configuration turns it off) until an explicit
//! `POST /api/experimental/mcp/:server/connect`. Failed connects are recorded
//! and reported truthfully; connects to the same server are serialized so two
//! requests cannot spawn two processes.
//!
//! `PUT`/`DELETE /api/experimental/mcp/:server` merge `mcp.servers.<name>` into
//! the highest-precedence global `opencode.jsonc` (atomic rewrite), update the
//! in-memory map and, for deletion, shut the client down. Connected tool
//! snapshots are cached so [`McpManager::connected_tools`] is synchronous for
//! the runtime's tool provider.

mod catalog;
mod handlers;
mod manager;
mod persist;
mod routes;

pub use handlers::{STATUS_EVENT, connect, delete, disconnect, list, put, resource};
pub use manager::{ConnectCounts, McpManager};
pub use routes::routes;

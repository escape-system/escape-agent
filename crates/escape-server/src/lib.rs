//! HTTP/SSE server for escape-agent.
//!
//! Phase 0 slice: info, location, pairing, auth, SSE connect/heartbeat and the
//! static fallback. The full route table is defined in `docs/02-protocol.md`.

pub mod auth;
pub mod bus;
pub mod config_sync;
pub mod data;
pub mod error;
pub mod observer_host;
pub mod pairing;
pub mod permission;
pub mod router;
pub mod routes;
pub mod sse;

pub use router::{bind, catalog_from_config, router, serve};
pub mod session_token;
pub mod static_files;

mod state;

pub use bus::BusSink;
pub use config_sync::{apply_search_defaults, spawn_config_sync};
pub use data::update::{
    UpdateAccepted, UpdateApplyRequest, UpdateController, UpdateRollbackRequest,
    UpdateUnquarantineRequest,
};
pub use permission::{PendingPermissionSnapshot, PermissionBroker};
pub use state::AppState;

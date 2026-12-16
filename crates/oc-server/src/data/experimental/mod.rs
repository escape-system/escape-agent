//! Experimental and debug routes that are not tied to a runtime service.
//!
//! These handlers are deliberately honest: features that need a service the
//! server does not have (media blobs, model generation, client MCP tunnels,
//! heap dumps, the v1 migration scanner) answer a documented `503`, `501` or
//! `404` instead of fabricating success. The two routes with real behavior are
//! the filesystem write (atomic, confined to the request location) and the
//! filesystem watch registry, which polls registered paths and publishes
//! `filesystem.changed` only when the file actually changed.
//!
//! `POST /api/location/reload` can only rescan skills: `ConfigService` is an
//! immutable snapshot, so the route never claims a full configuration reload.

mod generate;
mod location;
mod routes;
mod unavailable;
mod watch;
mod write;

pub use routes::{routes, routes_with_watch_interval};

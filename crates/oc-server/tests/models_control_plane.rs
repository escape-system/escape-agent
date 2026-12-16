//! Model control-plane routes: `GET /api/models/registry`,
//! `PUT /api/config/models` and `GET /api/experimental/usage/models`.
//!
//! Offline: a temp SQLite store, a temp config directory and an inline
//! (`OPENCODE_CONFIG_CONTENT`) configuration document. The PUT writer targets
//! the discovered global directory, which the harness points at a temp
//! `XDG_CONFIG_HOME`, so no process environment is mutated.

#[path = "models_control_plane/auth.rs"]
mod auth;
#[path = "models_control_plane/health.rs"]
mod health;
#[path = "models_control_plane/put.rs"]
mod put;
#[path = "models_control_plane/quota.rs"]
mod quota;
#[path = "models_control_plane/registry.rs"]
mod registry;
#[path = "models_control_plane/support.rs"]
mod support;
#[path = "models_control_plane/usage.rs"]
mod usage;

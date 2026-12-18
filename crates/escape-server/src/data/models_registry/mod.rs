//! Model control plane: `GET /api/models/registry` and `PUT /api/config/models`.
//!
//! The wire contract is frozen in `docs/02-protocol.md` ("Model control plane")
//! and `docs/17-interfaces.md`. The registry is one call for the Models tab:
//! the catalog models with visibility/favorite/note, the last-120 h usage
//! rollup and the configured quotas, plus the `models` config block echo.
//!
//! Both handlers read the live `escape_config::ConfigService` models cell through
//! [`assembly::effective_models`] (`ConfigService::models_section`), so the
//! block a PUT published is the block the next GET describes; nothing is
//! re-read from disk on read.
//!
//! [`put_models`] is typed, validates every model reference against the catalog
//! **before** touching the file, then deep-merges the supplied keys onto the
//! `models` block read back from disk and rewrites the document atomically
//! through the shared writer in [`crate::data::config_patch`]. The committed
//! block is then pushed into the models cell (`ConfigService::set_models`,
//! which bumps `models_revision`) and the response echo is built by the same
//! path as a GET from that cell, so PUT and GET cannot disagree.
//!
//! A change takes effect without a restart: the PUT response carries
//! `Cache-Control: no-store` and `x-escape-config-reloaded: models`. Only an
//! external edit of the config file still needs one — nothing watches that
//! file, so it reaches the cell on the next process start or an explicit
//! `ConfigService::refresh_models_from_disk` call.

mod assembly;
mod config;
mod handlers;
mod usage;
mod validation;
mod wire;

pub use handlers::{RegistryQuery, put_models, registry};
pub(crate) use usage::{UsageAccum, model_usage_since};
pub use wire::{ModelsPatch, RegistryBody};
// Kept at the original module path even though callers only use it inside `usage`.
#[allow(unused_imports)]
pub(crate) use usage::scan_usage;

/// Window the per-model usage rollup reports when `models.quota.window_hours`
/// is absent, in hours.
const USAGE_WINDOW_HOURS: i64 = 120;
/// Bound on the registry model list, so a pathological catalog cannot produce
/// an unbounded response.
const MAX_MODELS: usize = 1000;
/// Bound on one fallback chain, in entries, on write and on the echo.
const MAX_CHAIN: usize = 16;
/// Bound on the session tree walk a `sessionID` scope may cover.
const MAX_SUBTREE_SESSIONS: usize = 500;
/// Default reserve share when `models.quota.reserve_percent` is absent (matches runtime `parse_quota`).
const DEFAULT_RESERVE_PERCENT: i64 = 0;
/// Documented default quota window when `models.quota.window_hours` is absent.
const DEFAULT_QUOTA_WINDOW_HOURS: i64 = 5;
/// Documented default hop limit on the wire when `fallback.max_hops` is absent.
const DEFAULT_MAX_HOPS: u32 = 2;

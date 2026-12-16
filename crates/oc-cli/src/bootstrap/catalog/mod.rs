//! Catalog bootstrap helpers: legacy provider opt-ins, provider rate limits,
//! cached provider model overlays, and the background catalog refresh loop.

mod fetch;
mod providers;
mod refresh;
mod sync;

// Preserve `crate::bootstrap::catalog::antigravity_legacy_oauth_enabled` (used by crate tests only).
#[allow(unused_imports)]
pub(crate) use providers::antigravity_legacy_oauth_enabled;
pub(super) use providers::{
    apply_cached_nous_models, apply_cached_opencode_go_models, configure_provider_rate_limits,
    open_legacy_antigravity,
};
pub(super) use refresh::spawn_catalog_refresh_loop;

//! Server wiring: store/config/catalog, extensions, runtime and background tasks.

mod bridge;
mod catalog;
mod lifecycle;
mod runtime;
mod services;

#[cfg(test)]
mod tests;

pub(crate) use bridge::attach_acp_mcp_bridge;
#[cfg(test)]
pub(crate) use catalog::antigravity_legacy_oauth_enabled;
#[cfg(test)]
use catalog::configure_provider_rate_limits;
pub(crate) use lifecycle::{shutdown_services, start_background_tasks};
pub(crate) use runtime::{Extensions, attach_extensions, attach_runtime};
#[cfg(test)]
use services::load_initial_catalog_sync;
pub(crate) use services::{Services, open_services, open_store};

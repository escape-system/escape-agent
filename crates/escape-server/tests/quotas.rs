//! Offline HTTP scenario tests for unified multi-provider quota, balance,
//! rate-limit header telemetry, `OpenRouter` management key, and local usage routes.

#[path = "quotas/harness.rs"]
mod harness;
#[path = "quotas/keys.rs"]
mod keys;
#[path = "quotas/live.rs"]
mod live;
#[path = "quotas/mocks.rs"]
mod mocks;
#[path = "quotas/opendesign.rs"]
mod opendesign;
#[path = "quotas/providers.rs"]
mod providers;
#[path = "quotas/support.rs"]
mod support;
#[path = "quotas/usage.rs"]
mod usage;

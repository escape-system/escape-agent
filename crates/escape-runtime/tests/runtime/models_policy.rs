//! `models` control-plane policy in the spawn chooser: chain precedence, quota
//! denial, fail-loud exhaustion and the no-config regression.
//!
//! Every test is offline: temp config, temp SQLite, scripted model, and the
//! usage rollup is seeded by writing assistant rows directly.

#[path = "models_policy/chain_policy.rs"]
mod chain_policy;
#[path = "models_policy/compaction_policy.rs"]
mod compaction_policy;
#[path = "models_policy/helpers.rs"]
mod helpers;
#[path = "models_policy/model_id_resolution.rs"]
mod model_id_resolution;
#[path = "models_policy/quota_policy.rs"]
mod quota_policy;
#[path = "models_policy/turn_fallback.rs"]
mod turn_fallback;

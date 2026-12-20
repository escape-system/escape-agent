//! End-to-end tests for discovery precedence, JSONC, substitution, V1 aliases,
//! agents and permission evaluation. Every test uses its own temporary
//! directory and env map; nothing touches real user configuration.

#[path = "config/agents.rs"]
mod agents;
#[path = "config/automations_and_perf.rs"]
mod automations_and_perf;
#[path = "config/builtin_agents.rs"]
mod builtin_agents;
#[path = "config/helpers.rs"]
mod helpers;
#[path = "config/loading.rs"]
mod loading;
#[path = "config/permissions.rs"]
mod permissions;
#[path = "config/v1_aliases.rs"]
mod v1_aliases;

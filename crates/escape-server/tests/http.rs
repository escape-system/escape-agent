//! Scenario tests through the real router.

#[path = "http/agents.rs"]
mod agents;
#[path = "http/audit_errors.rs"]
mod audit_errors;
#[path = "http/audit_routes.rs"]
mod audit_routes;
#[path = "http/auth.rs"]
mod auth;
#[path = "http/deploy_404.rs"]
mod deploy_404;
#[path = "http/deploy_auth.rs"]
mod deploy_auth;
#[path = "http/deploy_history.rs"]
mod deploy_history;
#[path = "http/deploy_routes.rs"]
mod deploy_routes;
#[path = "http/info.rs"]
mod info;
#[path = "http/messages.rs"]
mod messages;
#[path = "http/mission_errors.rs"]
mod mission_errors;
#[path = "http/mission_routes.rs"]
mod mission_routes;
#[path = "http/mission_support.rs"]
mod mission_support;
#[path = "http/models.rs"]
mod models;
#[path = "http/pairing.rs"]
mod pairing;
#[path = "http/sse.rs"]
mod sse;
#[path = "http/static_compression.rs"]
mod static_compression;
#[path = "http/static_serving.rs"]
mod static_serving;
#[path = "http/support.rs"]
mod support;
#[path = "http/waits.rs"]
mod waits;
#[path = "http/waits_events.rs"]
mod waits_events;
#[path = "http/waits_parallel.rs"]
mod waits_parallel;
#[path = "http/waits_shell.rs"]
mod waits_shell;
#[path = "http/waits_support.rs"]
mod waits_support;
#[path = "http/workspace_budget.rs"]
mod workspace_budget;
#[path = "http/workspace_routes.rs"]
mod workspace_routes;

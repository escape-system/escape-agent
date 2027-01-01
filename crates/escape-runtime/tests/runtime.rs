//! Offline end-to-end tests for the session actor and turn loop.
//!
//! Every test uses a temp SQLite database, a temp config tree and a scripted
//! model client; no network credentials or HTTP servers are involved.

#[path = "runtime/actor_death.rs"]
mod actor_death;
#[path = "runtime/actor_error_terminal.rs"]
mod actor_error_terminal;
#[path = "runtime/audit_support.rs"]
mod audit_support;
#[path = "runtime/audit_warnings.rs"]
mod audit_warnings;
#[path = "runtime/automations/mod.rs"]
mod automations;
#[path = "runtime/capability_delegation.rs"]
mod capability_delegation;
#[path = "runtime/capability_deploy_gate.rs"]
mod capability_deploy_gate;
#[path = "runtime/capability_manifest.rs"]
mod capability_manifest;
#[path = "runtime/capability_pdp.rs"]
mod capability_pdp;
#[path = "runtime/capability_profile.rs"]
mod capability_profile;
#[path = "runtime/context_boxes.rs"]
mod context_boxes;
#[path = "runtime/deploy.rs"]
mod deploy;
#[path = "runtime/deploy_crash.rs"]
mod deploy_crash;
#[path = "runtime/deploy_faults.rs"]
mod deploy_faults;
#[path = "runtime/deploy_support.rs"]
mod deploy_support;
#[path = "runtime/deploy_tool.rs"]
mod deploy_tool;
#[path = "runtime/instruction_scope.rs"]
mod instruction_scope;
#[path = "runtime/job_conveyor.rs"]
mod job_conveyor;
#[path = "runtime/key_pool.rs"]
mod key_pool;
#[path = "runtime/lane_subscriber.rs"]
mod lane_subscriber;
#[path = "runtime/materialized_delivery.rs"]
mod materialized_delivery;
#[path = "runtime/mission_lifecycle.rs"]
mod mission_lifecycle;
#[path = "runtime/mission_mirror.rs"]
mod mission_mirror;
#[path = "runtime/mission_plan.rs"]
mod mission_plan;
#[path = "runtime/mission_recovery_dedup.rs"]
mod mission_recovery_dedup;
#[path = "runtime/mission_recovery_helpers.rs"]
mod mission_recovery_helpers;
#[path = "runtime/mission_recovery_resume.rs"]
mod mission_recovery_resume;
#[path = "runtime/mission_recovery_verification.rs"]
mod mission_recovery_verification;
#[path = "runtime/mission_wait_ledger.rs"]
mod mission_wait_ledger;
#[path = "runtime/models_policy.rs"]
mod models_policy;
#[path = "runtime/observer.rs"]
mod observer;
#[path = "runtime/observer_advice.rs"]
mod observer_advice;
#[path = "runtime/plugin_hooks.rs"]
mod plugin_hooks;
#[path = "runtime/project_boxes.rs"]
mod project_boxes;
#[path = "runtime/recovery.rs"]
mod recovery;
#[path = "runtime/reliability.rs"]
mod reliability;
#[path = "runtime/request_envelope.rs"]
mod request_envelope;
#[path = "runtime/session_title_and_config/mod.rs"]
mod session_title_and_config;
#[path = "runtime/step_grants.rs"]
mod step_grants;
#[path = "runtime/stop.rs"]
mod stop;
#[path = "runtime/subagents/mod.rs"]
mod subagents;
#[path = "runtime/support.rs"]
mod support;
#[path = "runtime/tools_goals.rs"]
mod tools_goals;
#[path = "runtime/turn_budget.rs"]
mod turn_budget;
#[path = "runtime/turn_core.rs"]
mod turn_core;
#[path = "runtime/verify_async_pipeline.rs"]
mod verify_async_pipeline;
#[path = "runtime/verify_async_recipes.rs"]
mod verify_async_recipes;
#[path = "runtime/verify_async_repo_manifest.rs"]
mod verify_async_repo_manifest;
#[path = "runtime/verify_async_restart.rs"]
mod verify_async_restart;
#[path = "runtime/verify_async_snapshot.rs"]
mod verify_async_snapshot;
#[path = "runtime/verify_async_support.rs"]
mod verify_async_support;
#[path = "runtime/wave2_regressions.rs"]
mod wave2_regressions;
#[path = "runtime/write_budget.rs"]
mod write_budget;

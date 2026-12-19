//! Mission runtime fault-injection and incident replay suite
//! (`docs/34-mission-runtime.md` §6.4, §13.3).
//!
//! Scenario -> test map:
//! 1. Session scenario: `fault_session_scenario::session_scenario_denial_detach_verify_ladder_completion`
//! 2. Kill -9 / restart mid-mission: `fault_restart_mission::sigkill_preserves_mission_ledger_and_recovers_once`
//! 3. Provider 429/503: `fault_provider_retry::in_step_multi_key_rotation_stays_on_same_model`,
//!    `fault_provider_retry::retry_after_durable_retry_survives_restart_and_resumes_same_model`,
//!    `fault_provider_retry::service_unavailable_503_schedules_durable_retry_without_fallback`
//! 4. Step limit: `fault_step_limit::progress_extends_to_mission_cap_then_hard_cap_continuation`,
//!    `fault_step_limit::replay_grants_no_second_extension`
//! 5. Compaction: `fault_compaction::compaction_preserves_typed_mission_state_with_one_pair`
//! 6. Timeout/detach race + observer: `fault_timeout_observer::detach_wins_timeout_race_and_job_survives`,
//!    `fault_timeout_observer::silent_tool_escalates_ladder_in_order`,
//!    `fault_observer_progress::progressing_build_is_not_cancelled_by_observer`
//! 7. Deploy fault: `fault_deploy::staging_and_health_failures_leave_live_and_db_sidecars_untouched`,
//!    `fault_deploy::dry_run_and_db_target_rejection`,
//!    `fault_deploy::crash_after_swap_recovers_rolled_back_idempotently`
//! 8. Incident replay: `fault_replay_fixture::incident_fixture_replay_zero_capability_loss_and_deterministic`
//!
//! All scenarios are offline and deterministic: temp directories, temp SQLite,
//! scripted model clients (429/503 modeled with the same typed `LlmError`
//! variants `FakeProvider::Script::{RetryAfterOnce, Error}` produces), fake
//! command runners and shell health hooks, no network or API keys.

#![cfg_attr(windows, allow(dead_code))]
#![allow(
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::doc_markdown,
    clippy::needless_pass_by_value,
    clippy::unused_self,
    clippy::bool_to_int_with_if,
    clippy::default_trait_access,
    clippy::collapsible_match,
    clippy::collapsible_if
)]

#[path = "fault_injection/deploy_fixture.rs"]
mod deploy_fixture;
#[path = "fault_injection/fault_observer_progress.rs"]
mod fault_observer_progress;
#[path = "fault_injection/fault_restart_child.rs"]
mod fault_restart_child;
#[path = "fault_injection/fault_verification_wrap.rs"]
mod fault_verification_wrap;
#[path = "fault_injection/jobs_support.rs"]
mod jobs_support;
#[path = "fault_injection/observer_support.rs"]
mod observer_support;
#[path = "fault_injection/replay_fold.rs"]
mod replay_fold;
#[path = "fault_injection/replay_seed.rs"]
mod replay_seed;
#[path = "fault_injection/runtime_harness.rs"]
mod runtime_harness;
#[path = "fault_injection/server_harness.rs"]
mod server_harness;
#[path = "fault_injection/server_jobs.rs"]
mod server_jobs;
#[path = "fault_injection/support.rs"]
mod support;

#[path = "fault_injection/fault_compaction.rs"]
mod fault_compaction;
#[path = "fault_injection/fault_deploy.rs"]
mod fault_deploy;
#[path = "fault_injection/fault_provider_retry.rs"]
mod fault_provider_retry;
#[path = "fault_injection/fault_replay_fixture.rs"]
mod fault_replay_fixture;
#[path = "fault_injection/fault_restart_mission.rs"]
mod fault_restart_mission;
#[path = "fault_injection/fault_session_scenario.rs"]
mod fault_session_scenario;
#[path = "fault_injection/fault_step_limit.rs"]
mod fault_step_limit;
#[path = "fault_injection/fault_timeout_observer.rs"]
mod fault_timeout_observer;

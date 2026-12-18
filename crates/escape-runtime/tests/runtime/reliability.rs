//! Regression tests for the rework reliability invariants:
//! - Coordinator single completion delivery (`talk(kind="answer")` suppresses duplicate `<subagent>`)
//! - `Goal` ↔ `escape-jobs` verification gate (`goal_complete` blocks unverified code mutations)
//! - Goal automatic reopen on follow-up user prompts (`"Devam et"`)
//! - Transient `503`/transport delayed `escape-jobs` retry + `SessionRetryScheduled` + Stop cancellation
//! - Boot recovery auto-resume for interrupted active goals (respecting `idle_reason == "user"` and loop cap)

#[path = "reliability/coordinator.rs"]
mod coordinator;
#[path = "reliability/durable_retry.rs"]
mod durable_retry;
#[path = "reliability/durable_retry_backoff.rs"]
mod durable_retry_backoff;
#[path = "reliability/durable_retry_progress.rs"]
mod durable_retry_progress;
#[path = "reliability/durable_retry_restart.rs"]
mod durable_retry_restart;
#[path = "reliability/durable_retry_support.rs"]
mod durable_retry_support;
#[path = "reliability/goal_gate.rs"]
mod goal_gate;
#[path = "reliability/goal_recovery.rs"]
mod goal_recovery;
#[path = "reliability/helpers.rs"]
mod helpers;
#[path = "reliability/retry.rs"]
mod retry;
#[path = "reliability/subagent_retry.rs"]
mod subagent_retry;

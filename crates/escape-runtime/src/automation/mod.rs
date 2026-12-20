//! Durable scheduled automations (`docs/33-jobs.md`).
//!
//! [`AutomationService`] owns CRUD, timezone-aware trigger validation,
//! crash-safe prompt coalescing/rewake, silent `{ subagent }` child runs,
//! conveyor-backed shell runs (`JobKind::Command`), and the background ticker.
//! [`AutomationTools`] exposes `automation_create`, `automation_list`,
//! `automation_pause`, `automation_resume`, and `automation_delete` to turns.

mod error;
mod prompt;
mod runner;
mod service;
mod shell;
mod tool;

pub use error::AutomationError;
pub use service::AutomationService;
pub use tool::{AUTOMATION_COMMAND_PROMPT, AutomationTools};

/// Minimum repeat interval for prompt and shell automations (60 seconds).
pub const MIN_PROMPT_INTERVAL_MS: u64 = 60_000;
/// Minimum repeat interval reserved for future Code Mode automations (15 seconds).
pub const MIN_CODE_INTERVAL_MS: u64 = 15_000;
/// Delay threshold past `next_due_at` after which a one-shot `at` run is marked `late`.
pub const LATE_AFTER_MS: i64 = 60_000;
/// Backoff before retrying a scheduled automation when automations are disabled (1 hour).
pub const DISABLED_RETRY_MS: i64 = 3_600_000;
/// Backoff before retrying after an execution failure (5 minutes).
pub const FAILED_RETRY_MS: i64 = 300_000;
/// Maximum scheduler sleep interval between database polls (30 seconds).
pub const MAX_SLEEP_MS: u64 = 30_000;
/// Maximum number of due automations executed concurrently in one scheduler tick.
pub const TICK_CONCURRENCY: usize = 4;

//! Durable automations and bounded run-history records (`docs/33-jobs.md`).
//!
//! `automation.session_id` has no foreign key so deleting a session preserves
//! its automations. `automation_run` cascades on automation deletion and is
//! capped at 100 entries per automation.

mod model;
mod repo;
mod row;

pub use model::{AutomationRow, AutomationSettle, AutomationUpdate, NewAutomation};

pub(crate) const AUTOMATION_COLUMNS: &str = "id, project_id, session_id, directory, name, \
trigger_json, tz, action_json, status, next_due_at, expires_at, run_count, failures, \
last_run_at, last_message_id, last_outcome, last_output, retry_at, state_json, \
event_position_json, time_created, time_updated";

pub(crate) const AUTOMATION_RUN_COLUMNS: &str = "id, automation_id, cause, started_at, \
finished_at, duration_ms, outcome, output, session_id, message_id, job_id";

pub(crate) const DEFAULT_RUN_LIMIT: usize = 50;
pub(crate) const MAX_RUN_LIMIT: usize = 100;

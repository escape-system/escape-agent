//! Stored automation row, input, patch and optimistic-settle models.

use escape_types::{
    AutomationAction, AutomationEventPosition, AutomationId, AutomationInfo, AutomationOutcome,
    AutomationStatus, AutomationTime, AutomationTrigger, MessageId, ProjectId, SessionId,
};
use serde_json::Value;

/// Full stored record from `automation`, including scheduler-internal columns
/// (`failures`, `last_message_id`, `retry_at`, `event_position`).
#[derive(Debug, Clone, PartialEq)]
pub struct AutomationRow {
    pub id: AutomationId,
    pub project_id: ProjectId,
    pub session_id: Option<SessionId>,
    pub directory: String,
    pub name: String,
    pub trigger: AutomationTrigger,
    pub tz: String,
    pub action: AutomationAction,
    pub status: AutomationStatus,
    pub next_due_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub run_count: u64,
    pub failures: u64,
    pub last_run_at: Option<i64>,
    pub last_message_id: Option<MessageId>,
    pub last_outcome: Option<AutomationOutcome>,
    pub last_output: Option<String>,
    pub retry_at: Option<i64>,
    pub state: Option<Value>,
    pub event_position: Option<AutomationEventPosition>,
    pub time_created: i64,
    pub time_updated: i64,
}

impl AutomationRow {
    /// Projects this stored row onto the wire [`AutomationInfo`] shape.
    #[must_use]
    pub fn to_info(&self, running: Option<bool>) -> AutomationInfo {
        AutomationInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            project_id: self.project_id.clone(),
            session_id: self.session_id.clone(),
            directory: self.directory.clone(),
            trigger: self.trigger.clone(),
            tz: self.tz.clone(),
            action: self.action.clone(),
            expires: self.expires_at,
            status: self.status,
            next_due_at: self.next_due_at,
            run_count: self.run_count,
            failures: (self.failures > 0).then_some(self.failures),
            last_run_at: self.last_run_at,
            last_outcome: self.last_outcome,
            last_output: self.last_output.clone(),
            running,
            state: self.state.clone(),
            time: AutomationTime {
                created: self.time_created,
                updated: self.time_updated,
            },
        }
    }
}

/// Input for [`crate::Store::create_automation`].
#[derive(Debug, Clone)]
pub struct NewAutomation {
    /// Optional explicit id; generated as `aut_…` when `None`.
    pub id: Option<AutomationId>,
    pub project_id: ProjectId,
    pub session_id: Option<SessionId>,
    pub directory: String,
    pub name: String,
    pub trigger: AutomationTrigger,
    pub tz: String,
    pub action: AutomationAction,
    pub status: AutomationStatus,
    pub next_due_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub state: Option<Value>,
    pub event_position: Option<AutomationEventPosition>,
    pub time_created: i64,
}

/// Fields [`crate::Store::update_automation`] may modify.
///
/// For double-optional fields, `None` leaves the stored column unchanged while
/// `Some(None)` clears it to SQL `NULL`.
#[derive(Debug, Clone, Default)]
pub struct AutomationUpdate {
    pub name: Option<String>,
    pub trigger: Option<AutomationTrigger>,
    pub tz: Option<String>,
    pub action: Option<AutomationAction>,
    pub expires_at: Option<Option<i64>>,
    pub next_due_at: Option<Option<i64>>,
    pub status: Option<AutomationStatus>,
    pub retry_at: Option<Option<i64>>,
    pub failures: Option<u64>,
}

/// Optimistic concurrency update applied by [`crate::Store::settle_automation`].
#[derive(Debug, Clone)]
pub struct AutomationSettle {
    pub status: AutomationStatus,
    pub next_due_at: Option<i64>,
    pub run_count: u64,
    pub failures: u64,
    pub last_run_at: Option<i64>,
    pub last_message_id: Option<MessageId>,
    pub last_outcome: Option<AutomationOutcome>,
    pub last_output: Option<String>,
    pub retry_at: Option<i64>,
    pub state: Option<Value>,
    pub time_updated: i64,
}

//! Upstream-parity automation wire model (`docs/33-jobs.md`).
//!
//! Automations are durable, project/directory-scoped scheduled (or MCP-event)
//! triggers with `aut_` IDs. They coexist with the `escape-jobs` conveyor belt:
//! shell automations dispatch `JobKind::Command` onto the conveyor while keeping
//! their own lifecycle, pause/resume, output cap, and run-history projections.
//!
//! Wire rules (`AGENTS.md`):
//! - optional fields are omitted, never `null`;
//! - timestamps are epoch milliseconds;
//! - `{ session, subagent }` targets are rejected via `deny_unknown_fields`.

use std::collections::BTreeMap;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::id::{AutomationId, MessageId, ProjectId, SessionId};

/// Maximum UTF-8 bytes persisted in `automation.last_output` and run excerpts.
pub const AUTOMATION_MAX_OUTPUT_BYTES: usize = 32 * 1024;

/// Derive the deterministic child session ID used for `{ subagent }` prompt runs.
#[must_use]
pub fn automation_run_session_id(id: &AutomationId, run: u64) -> SessionId {
    SessionId::from_wire(format!("ses_{}_{run}", id.as_str()))
}

/// Whether a session is a `{ subagent }` automation child session, which
/// finishes without reporting to or waking its parent.
#[must_use]
pub fn is_automation_run_session(session_id: &str) -> bool {
    session_id.starts_with("ses_aut_")
}

/// Truncate UTF-8 output to at most `max_bytes` bytes keeping the trailing bytes
/// (matching upstream `boundedOutput` behavior for shell/error tails).
#[must_use]
pub fn bound_automation_output(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

/// When an automation runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AutomationTrigger {
    /// Runs once at an offset instant, wall-clock time in `tz`, or `"in <duration>"`.
    At {
        at: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    /// Runs repeatedly every duration (e.g. `"5 minutes"`, `"2 hours"`).
    Every {
        every: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    /// Runs on a five-field (or six-field single-second) cron expression in `tz`.
    Cron {
        cron: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    /// Runs on push delivery from a connected MCP server.
    Event {
        server: String,
        event: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<BTreeMap<String, Value>>,
    },
}

impl AutomationTrigger {
    /// Return the configured timezone string if this is a timer trigger.
    #[must_use]
    pub fn tz(&self) -> Option<&str> {
        match self {
            Self::At { tz, .. } | Self::Every { tz, .. } | Self::Cron { tz, .. } => tz.as_deref(),
            Self::Event { .. } => None,
        }
    }

    /// Return whether this is an MCP event trigger.
    #[must_use]
    pub const fn is_event(&self) -> bool {
        matches!(self, Self::Event { .. })
    }
}

/// Where a prompt action delivers its prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AutomationTarget {
    /// Deliver to an existing session ID.
    Session(SessionTarget),
    /// Spawn a new child session for a subagent on every run.
    Subagent(SubagentTarget),
}

/// Existing-session prompt target (rejects unknown fields so `{session, subagent}` fails).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTarget {
    pub session: SessionId,
}

/// Subagent prompt target (rejects unknown fields so `{session, subagent}` fails).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentTarget {
    pub subagent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Stored automation action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AutomationAction {
    /// Deliver a prompt to an existing session or spawn a subagent child session.
    Prompt {
        prompt: String,
        to: AutomationTarget,
    },
    /// Execute a confined Code Mode JS script (rejected honestly until runtime lands).
    Code {
        code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<Value>,
    },
    /// Run a fixed shell command through the `escape-jobs` conveyor.
    Shell { command: String },
}

/// Caller-supplied automation action (prompt target defaults to creating session).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum AutomationActionInput {
    Prompt {
        prompt: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        to: Option<AutomationTarget>,
    },
    Code {
        code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<Value>,
    },
    Shell {
        command: String,
    },
}

/// Lifecycle state of an automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutomationStatus {
    Active,
    Paused,
    Done,
}

impl AutomationStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
        }
    }
}

impl FromStr for AutomationStatus {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "done" => Ok(Self::Done),
            other => Err(format!("unknown automation status {other:?}")),
        }
    }
}

/// Outcome recorded for the latest run (or a single `automation_run` entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutomationOutcome {
    Fired,
    Late,
    Skipped,
    Disabled,
    Failed,
    Expired,
}

impl AutomationOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fired => "fired",
            Self::Late => "late",
            Self::Skipped => "skipped",
            Self::Disabled => "disabled",
            Self::Failed => "failed",
            Self::Expired => "expired",
        }
    }
}

impl FromStr for AutomationOutcome {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "fired" => Ok(Self::Fired),
            "late" => Ok(Self::Late),
            "skipped" => Ok(Self::Skipped),
            "disabled" => Ok(Self::Disabled),
            "failed" => Ok(Self::Failed),
            "expired" => Ok(Self::Expired),
            other => Err(format!("unknown automation outcome {other:?}")),
        }
    }
}

/// Cause recorded for one `automation_run` history entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutomationRunCause {
    Scheduled,
    Manual,
    Event,
    Resume,
}

impl AutomationRunCause {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Event => "event",
            Self::Resume => "resume",
        }
    }
}

impl FromStr for AutomationRunCause {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "scheduled" => Ok(Self::Scheduled),
            "manual" => Ok(Self::Manual),
            "event" => Ok(Self::Event),
            "resume" => Ok(Self::Resume),
            other => Err(format!("unknown automation run cause {other:?}")),
        }
    }
}

/// Epoch-ms creation and modification timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationTime {
    pub created: i64,
    pub updated: i64,
}

/// Event watch replay cursor and authorizing agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutomationEventPosition {
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Wire representation of one automation (`GET /api/experimental/automation`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationInfo {
    pub id: AutomationId,
    pub name: String,
    #[serde(rename = "projectID")]
    pub project_id: ProjectId,
    #[serde(rename = "sessionID", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub directory: String,
    pub trigger: AutomationTrigger,
    pub tz: String,
    pub action: AutomationAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<i64>,
    pub status: AutomationStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<i64>,
    pub run_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failures: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_outcome: Option<AutomationOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    pub time: AutomationTime,
}

/// Wire representation of one run history entry (`GET .../automation/{id}/runs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunRecord {
    pub id: String,
    #[serde(rename = "automationID")]
    pub automation_id: AutomationId,
    pub cause: AutomationRunCause,
    pub started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub outcome: AutomationOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(rename = "sessionID", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(rename = "messageID", skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(rename = "jobID", skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

/// Request body for `POST /api/experimental/automation`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationCreateInput {
    #[serde(rename = "sessionID", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    pub name: String,
    pub trigger: AutomationTrigger,
    pub action: AutomationActionInput,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
}

/// Request body for `PATCH /api/experimental/automation/{id}` (Escape edit extension).
///
/// `clear_expires: true` removes an existing expiry timestamp when `expires` is omitted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationPatchInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<AutomationTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<AutomationActionInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_expires: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_rejects_mixed_session_and_subagent() {
        let mixed = serde_json::json!({
            "session": "ses_123",
            "subagent": "explore"
        });
        assert!(serde_json::from_value::<AutomationTarget>(mixed).is_err());

        let sess = serde_json::json!({ "session": "ses_123" });
        assert_eq!(
            serde_json::from_value::<AutomationTarget>(sess).unwrap(),
            AutomationTarget::Session(SessionTarget {
                session: SessionId::from_wire("ses_123"),
            })
        );

        let sub = serde_json::json!({ "subagent": "explore", "model": "malibu/deepseek-v4.1-flash-1214" });
        assert_eq!(
            serde_json::from_value::<AutomationTarget>(sub).unwrap(),
            AutomationTarget::Subagent(SubagentTarget {
                subagent: "explore".to_owned(),
                model: Some("malibu/deepseek-v4.1-flash-1214".to_owned()),
            })
        );
    }

    #[test]
    fn run_session_id_and_utf8_bounding() {
        let id = AutomationId::from_wire("aut_0123456789abABCDEFGHIJKLMN");
        let run_sid = automation_run_session_id(&id, 3);
        assert_eq!(run_sid.as_str(), "ses_aut_0123456789abABCDEFGHIJKLMN_3");
        assert!(is_automation_run_session(run_sid.as_str()));
        assert!(!is_automation_run_session("ses_normal"));

        let text = "başlangıç-şğüöçı-son";
        let bounded = bound_automation_output(text, 7);
        assert!(bounded.len() <= 7);
        assert!(bounded.ends_with("son"));
    }

    #[test]
    fn info_omits_none_fields_and_roundtrips() {
        let info = AutomationInfo {
            id: AutomationId::from_wire("aut_test"),
            name: "Nightly check".to_owned(),
            project_id: ProjectId::from_wire("prj_test"),
            session_id: None,
            directory: "/work".to_owned(),
            trigger: AutomationTrigger::Cron {
                cron: "0 9 * * 1-5".to_owned(),
                tz: Some("Europe/Istanbul".to_owned()),
            },
            tz: "Europe/Istanbul".to_owned(),
            action: AutomationAction::Shell {
                command: "cargo test".to_owned(),
            },
            expires: None,
            status: AutomationStatus::Active,
            next_due_at: Some(1_800_000_000_000),
            run_count: 2,
            failures: None,
            last_run_at: Some(1_799_999_000_000),
            last_outcome: Some(AutomationOutcome::Fired),
            last_output: Some("Exit code: 0".to_owned()),
            running: Some(false),
            state: None,
            time: AutomationTime {
                created: 1_799_000_000_000,
                updated: 1_799_999_000_000,
            },
        };
        let encoded = serde_json::to_value(&info).unwrap();
        assert!(!encoded.to_string().contains("null"));
        assert_eq!(
            serde_json::from_value::<AutomationInfo>(encoded).unwrap(),
            info
        );
    }
}

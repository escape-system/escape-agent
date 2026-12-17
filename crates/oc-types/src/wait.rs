//! Wait Manager wire types (`docs/34-mission-runtime.md` §4.2, §8.1).
//!
//! A wait is a per-session foreground or background unit of work tracked by the
//! runtime. `WaitInfo` is the single source of truth for session blocking and
//! detach eligibility on the wire.

use serde::{Deserialize, Serialize};

use crate::id::WaitId;

/// Kind of wait registered with the Wait Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaitKind {
    /// A shell command job waiting on the conveyor.
    Shell,
    /// A foreground subagent child session.
    Subagent,
    /// Any other wait (never backgroundable).
    Other,
}

/// Lifecycle state of a wait.
///
/// `foreground` and `detached` are active; `completed`, `failed`, `cancelled`
/// and `timeout` are terminal and absorbing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaitStatus {
    /// Blocking the session turn.
    Foreground,
    /// Running in the background; the turn already returned.
    Detached,
    /// Finished successfully.
    Completed,
    /// Finished with a failure outcome.
    Failed,
    /// Cancelled by user/observer/runtime.
    Cancelled,
    /// Timed out before completion.
    Timeout,
}

impl WaitStatus {
    /// Whether the wait is still active (`foreground` or `detached`).
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Foreground | Self::Detached)
    }

    /// Whether the wait has reached a terminal state.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        !self.is_active()
    }
}

/// Wire description of one registered wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitInfo {
    /// Wait id (`wait_…`).
    pub id: WaitId,
    /// Owning session id.
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// Provider tool-call id that owns the wait.
    #[serde(rename = "toolCallID")]
    pub tool_call_id: String,
    /// Wait kind.
    pub kind: WaitKind,
    /// Job id, child session id, or other target id.
    #[serde(rename = "targetID")]
    pub target_id: String,
    /// Whether `request_background` may detach this wait.
    #[serde(rename = "canBackground")]
    pub can_background: bool,
    /// Current lifecycle state.
    pub status: WaitStatus,
    /// Creation time in epoch milliseconds.
    pub created: i64,
    /// Time the wait was detached, when it transitioned to `detached`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detached: Option<i64>,
    /// Time the wait reached a terminal state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled: Option<i64>,
    /// Optional terminal reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_enums_serialize_lowercase() {
        for (kind, wire) in [
            (WaitKind::Shell, "shell"),
            (WaitKind::Subagent, "subagent"),
            (WaitKind::Other, "other"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), serde_json::json!(wire));
            let parsed: WaitKind = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(parsed, kind);
        }
        for (status, wire) in [
            (WaitStatus::Foreground, "foreground"),
            (WaitStatus::Detached, "detached"),
            (WaitStatus::Completed, "completed"),
            (WaitStatus::Failed, "failed"),
            (WaitStatus::Cancelled, "cancelled"),
            (WaitStatus::Timeout, "timeout"),
        ] {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(wire)
            );
            let parsed: WaitStatus = serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(parsed, status);
        }
    }

    #[test]
    fn wait_info_uses_acronym_camel_case_and_omits_optionals() {
        let info = WaitInfo {
            id: WaitId::from_wire("wait_01H"),
            session_id: "ses_1".to_owned(),
            tool_call_id: "call_1".to_owned(),
            kind: WaitKind::Shell,
            target_id: "job_1".to_owned(),
            can_background: true,
            status: WaitStatus::Foreground,
            created: 1_760_000_000_000,
            detached: None,
            settled: None,
            reason: None,
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "wait_01H",
                "sessionID": "ses_1",
                "toolCallID": "call_1",
                "kind": "shell",
                "targetID": "job_1",
                "canBackground": true,
                "status": "foreground",
                "created": 1_760_000_000_000_i64
            })
        );
        assert!(!json.to_string().contains("null"));
        assert!(WaitStatus::Foreground.is_active());
        assert!(!WaitStatus::Foreground.is_terminal());
        assert!(WaitStatus::Detached.is_active());
        assert!(WaitStatus::Completed.is_terminal());
        assert!(WaitStatus::Timeout.is_terminal());

        let detached = WaitInfo {
            status: WaitStatus::Detached,
            detached: Some(1_760_000_001_000),
            ..info
        };
        let detached_json = serde_json::to_value(&detached).unwrap();
        assert_eq!(detached_json["detached"], 1_760_000_001_000_i64);
        assert!(detached_json.get("settled").is_none());
        let round_trip: WaitInfo = serde_json::from_value(detached_json).unwrap();
        assert_eq!(round_trip, detached);
    }
}

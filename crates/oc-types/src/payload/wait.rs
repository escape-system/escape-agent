//! Wait Manager event payloads (`docs/34-mission-runtime.md` §4.2, §5.1, §8.2).
//!
//! `session.wait.updated` is ephemeral on the wire (clients resync with
//! `GET /api/session/{sid}/waits`); the ledger payloads below are durable=false
//! v1 because the runtime appends them directly to `mission_event` instead of
//! the session event log.

use serde::{Deserialize, Serialize};

use crate::wait::WaitInfo;

use super::EventPayload;

/// `session.wait.updated` (ephemeral v1).
///
/// Emitted whenever a wait is registered, detached or settled. Clients resync
/// with `GET /api/session/{sid}/waits` after a reconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWaitUpdated {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub wait: WaitInfo,
}

impl_event_payload!(SessionWaitUpdated, "session.wait.updated", false, 1);

/// `wait.registered` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitRegistered {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub wait: WaitInfo,
}

impl_event_payload!(WaitRegistered, "wait.registered", false, 1);

/// `wait.detached` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitDetached {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub wait: WaitInfo,
}

impl_event_payload!(WaitDetached, "wait.detached", false, 1);

/// `wait.settled` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitSettled {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub wait: WaitInfo,
}

impl_event_payload!(WaitSettled, "wait.settled", false, 1);

/// `wait.background_requested` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitBackgroundRequested {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "detachedWaitIDs")]
    pub detached_wait_ids: Vec<String>,
    pub noop: bool,
}

impl_event_payload!(
    WaitBackgroundRequested,
    "wait.background_requested",
    false,
    1
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::WaitId;
    use crate::wait::{WaitInfo, WaitKind, WaitStatus};

    fn wait() -> WaitInfo {
        WaitInfo {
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
        }
    }

    #[test]
    fn wait_ledger_payloads_match_the_wire_shape() {
        let registered = WaitRegistered {
            session_id: "ses_1".to_owned(),
            wait: wait(),
        };
        assert_eq!(
            registered.data(),
            serde_json::json!({
                "sessionID": "ses_1",
                "wait": {
                    "id": "wait_01H",
                    "sessionID": "ses_1",
                    "toolCallID": "call_1",
                    "kind": "shell",
                    "targetID": "job_1",
                    "canBackground": true,
                    "status": "foreground",
                    "created": 1_760_000_000_000_i64
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<WaitRegistered>(registered.data()).unwrap(),
            registered
        );

        let detached = WaitDetached {
            session_id: "ses_1".to_owned(),
            wait: WaitInfo {
                status: WaitStatus::Detached,
                detached: Some(1_760_000_001_000),
                ..wait()
            },
        };
        let detached_data = detached.data();
        assert_eq!(detached_data["wait"]["status"], "detached");
        assert_eq!(detached_data["wait"]["detached"], 1_760_000_001_000_i64);
        assert!(detached_data["wait"].get("settled").is_none());

        let settled = WaitSettled {
            session_id: "ses_1".to_owned(),
            wait: WaitInfo {
                status: WaitStatus::Completed,
                detached: Some(1_760_000_001_000),
                settled: Some(1_760_000_002_000),
                ..wait()
            },
        };
        let settled_data = settled.data();
        assert_eq!(settled_data["wait"]["status"], "completed");
        assert_eq!(settled_data["wait"]["settled"], 1_760_000_002_000_i64);

        let background = WaitBackgroundRequested {
            session_id: "ses_1".to_owned(),
            detached_wait_ids: vec!["wait_01H".to_owned()],
            noop: false,
        };
        assert_eq!(
            background.data(),
            serde_json::json!({
                "sessionID": "ses_1",
                "detachedWaitIDs": ["wait_01H"],
                "noop": false
            })
        );
        assert!(!background.data().to_string().contains("null"));
    }
}

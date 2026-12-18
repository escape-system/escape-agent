//! Mission ledger event payloads (`docs/34-mission-runtime.md` §5.1, §7.3).
//!
//! These payloads are ledger-only in v1 (`durable = false`): the runtime
//! persists them as `mission_event` rows instead of emitting them into the
//! durable session event log.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{CapabilityGrant, CapabilityProfile};
use crate::mission::MissionStatus;

use super::EventPayload;

/// `mission.created` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionCreated {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    #[serde(rename = "rootSessionID")]
    pub root_session_id: String,
    #[serde(rename = "parentMissionID", skip_serializing_if = "Option::is_none")]
    pub parent_mission_id: Option<String>,
    pub status: MissionStatus,
    pub objective: String,
    pub constraints: Vec<String>,
    #[serde(rename = "capabilityProfile")]
    pub capability_profile: CapabilityProfile,
    pub budget: Value,
}

impl_event_payload!(MissionCreated, "mission.created", false, 1);

/// `mission.status.changed` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionStatusChanged {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    pub from: MissionStatus,
    pub to: MissionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl_event_payload!(MissionStatusChanged, "mission.status.changed", false, 1);

/// `mission.goal.updated` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionGoalUpdated {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    pub objective: String,
}

impl_event_payload!(MissionGoalUpdated, "mission.goal.updated", false, 1);

/// `mission.constraints.updated` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionConstraintsUpdated {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    pub constraints: Vec<String>,
}

impl_event_payload!(
    MissionConstraintsUpdated,
    "mission.constraints.updated",
    false,
    1
);

/// `mission.capability.updated` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionCapabilityUpdated {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    #[serde(rename = "capabilityProfile")]
    pub capability_profile: CapabilityProfile,
}

impl_event_payload!(
    MissionCapabilityUpdated,
    "mission.capability.updated",
    false,
    1
);

/// `mission.capability.delegated` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionCapabilityDelegated {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "sourceSessionID", skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    pub grants: Vec<CapabilityGrant>,
}

impl_event_payload!(
    MissionCapabilityDelegated,
    "mission.capability.delegated",
    false,
    1
);

/// `mission.budget.updated` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionBudgetUpdated {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    pub budget: Value,
}

impl_event_payload!(MissionBudgetUpdated, "mission.budget.updated", false, 1);

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> CapabilityProfile {
        CapabilityProfile {
            version: 1,
            grants: vec![CapabilityGrant {
                action: "fs.write".to_owned(),
                paths: Some(vec!["crates/**".to_owned()]),
                commands: None,
            }],
            protected_paths: None,
        }
    }

    #[test]
    fn mission_created_matches_the_wire_shape_and_omits_optionals() {
        let payload = MissionCreated {
            mission_id: "mis_1".to_owned(),
            root_session_id: "ses_1".to_owned(),
            parent_mission_id: None,
            status: MissionStatus::Active,
            objective: "ship P1".to_owned(),
            constraints: vec!["no unsafe".to_owned()],
            capability_profile: profile(),
            budget: serde_json::json!({"steps": 40}),
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "missionID": "mis_1",
                "rootSessionID": "ses_1",
                "status": "active",
                "objective": "ship P1",
                "constraints": ["no unsafe"],
                "capabilityProfile": {
                    "version": 1,
                    "grants": [{"action": "fs.write", "paths": ["crates/**"]}]
                },
                "budget": {"steps": 40}
            })
        );
        assert!(!data.to_string().contains("null"));
        let parsed: MissionCreated = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);

        let child = MissionCreated {
            mission_id: "mis_2".to_owned(),
            parent_mission_id: Some("mis_1".to_owned()),
            ..payload
        };
        assert_eq!(child.data()["parentMissionID"], "mis_1");
    }

    #[test]
    fn mission_update_payloads_match_the_wire_shape() {
        let status = MissionStatusChanged {
            mission_id: "mis_1".to_owned(),
            from: MissionStatus::Active,
            to: MissionStatus::Paused,
            reason: Some("user pause".to_owned()),
        };
        assert_eq!(
            status.data(),
            serde_json::json!({
                "missionID": "mis_1",
                "from": "active",
                "to": "paused",
                "reason": "user pause"
            })
        );

        let goal = MissionGoalUpdated {
            mission_id: "mis_1".to_owned(),
            objective: "new goal".to_owned(),
        };
        assert_eq!(
            goal.data(),
            serde_json::json!({"missionID": "mis_1", "objective": "new goal"})
        );

        let constraints = MissionConstraintsUpdated {
            mission_id: "mis_1".to_owned(),
            constraints: vec!["a".to_owned(), "b".to_owned()],
        };
        assert_eq!(
            constraints.data(),
            serde_json::json!({"missionID": "mis_1", "constraints": ["a", "b"]})
        );

        let capability = MissionCapabilityUpdated {
            mission_id: "mis_1".to_owned(),
            capability_profile: profile(),
        };
        assert_eq!(capability.data()["missionID"], "mis_1");
        assert_eq!(capability.data()["capabilityProfile"]["version"], 1);

        let delegated = MissionCapabilityDelegated {
            mission_id: "mis_1".to_owned(),
            session_id: "ses_child".to_owned(),
            source_session_id: None,
            grants: vec![CapabilityGrant {
                action: "verify".to_owned(),
                paths: None,
                commands: None,
            }],
        };
        let data = delegated.data();
        assert_eq!(
            data,
            serde_json::json!({
                "missionID": "mis_1",
                "sessionID": "ses_child",
                "grants": [{"action": "verify"}]
            })
        );
        assert!(data.get("sourceSessionID").is_none());
        assert!(!data.to_string().contains("null"));

        let budget = MissionBudgetUpdated {
            mission_id: "mis_1".to_owned(),
            budget: serde_json::json!({"maxSteps": 60}),
        };
        assert_eq!(
            budget.data(),
            serde_json::json!({"missionID": "mis_1", "budget": {"maxSteps": 60}})
        );
    }
}

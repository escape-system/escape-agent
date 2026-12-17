//! Plan DAG ledger event payloads (`docs/34-mission-runtime.md` §5.1, §7.3).

use serde::{Deserialize, Serialize};

use crate::mission::PlanNodeStatus;

use super::EventPayload;

/// `plan.node.upserted` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanNodeUpserted {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    #[serde(rename = "nodeID")]
    pub node_id: String,
    pub title: String,
    pub status: PlanNodeStatus,
    #[serde(rename = "dependsOn")]
    pub depends_on: Vec<String>,
    #[serde(rename = "ownerSessionID", skip_serializing_if = "Option::is_none")]
    pub owner_session_id: Option<String>,
    #[serde(rename = "parentID", skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
}

impl_event_payload!(PlanNodeUpserted, "plan.node.upserted", false, 1);

/// `plan.node.status.changed` (ledger-only v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanNodeStatusChanged {
    #[serde(rename = "missionID")]
    pub mission_id: String,
    #[serde(rename = "nodeID")]
    pub node_id: String,
    pub status: PlanNodeStatus,
}

impl_event_payload!(PlanNodeStatusChanged, "plan.node.status.changed", false, 1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_node_payloads_match_the_wire_shape_and_omit_optionals() {
        let upserted = PlanNodeUpserted {
            mission_id: "mis_1".to_owned(),
            node_id: "pln_a".to_owned(),
            title: "Implement store".to_owned(),
            status: PlanNodeStatus::InProgress,
            depends_on: vec!["pln_root".to_owned()],
            owner_session_id: None,
            parent_id: None,
        };
        let data = upserted.data();
        assert_eq!(
            data,
            serde_json::json!({
                "missionID": "mis_1",
                "nodeID": "pln_a",
                "title": "Implement store",
                "status": "in_progress",
                "dependsOn": ["pln_root"]
            })
        );
        assert!(!data.to_string().contains("null"));
        let parsed: PlanNodeUpserted = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, upserted);

        let owned = PlanNodeUpserted {
            owner_session_id: Some("ses_c".to_owned()),
            parent_id: Some("pln_root".to_owned()),
            ..upserted
        };
        let data = owned.data();
        assert_eq!(data["ownerSessionID"], "ses_c");
        assert_eq!(data["parentID"], "pln_root");

        let changed = PlanNodeStatusChanged {
            mission_id: "mis_1".to_owned(),
            node_id: "pln_a".to_owned(),
            status: PlanNodeStatus::Done,
        };
        assert_eq!(
            changed.data(),
            serde_json::json!({
                "missionID": "mis_1",
                "nodeID": "pln_a",
                "status": "done"
            })
        );
    }
}

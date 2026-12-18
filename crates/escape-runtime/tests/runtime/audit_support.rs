//! Shared fixtures for Session Audit runtime tests: fake resource probe and
//! store seeding helpers.

use std::path::Path;
use std::sync::Arc;

use escape_runtime::audit::{ResourceAvailability, ResourceProbe};
use escape_store::{NewEvent, NewMission, NewMissionEvent, NewRepair, PolicyDeniedRow, Store};
use serde_json::{Value, json};

use crate::support::{AllowAll, Harness, create_child, create_unrelated_root};

pub(crate) struct FakeProbe(pub(crate) ResourceAvailability);

impl ResourceProbe for FakeProbe {
    fn probe(&self, _path: &Path) -> ResourceAvailability {
        self.0
    }
}

pub(crate) const LOW_RESOURCES: ResourceAvailability = ResourceAvailability {
    disk_free_bytes: Some(1_000_000),
    ram_available_bytes: Some(2_000_000),
};

pub(crate) const UNKNOWN_RESOURCES: ResourceAvailability = ResourceAvailability {
    disk_free_bytes: None,
    ram_available_bytes: None,
};

pub(crate) async fn new_harness_with_tree() -> (Harness, String, String, String) {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let root = harness.session.clone();
    let child = create_child(&harness, &root, "ses_audit_child", "general").await;
    create_unrelated_root(&harness, "ses_audit_other").await;
    (harness, root, child, "ses_audit_other".to_owned())
}

pub(crate) async fn append_event(
    store: &Store,
    id: &str,
    session: &str,
    kind: &str,
    data: Value,
    created: i64,
) {
    store
        .append_event(NewEvent {
            id: id.to_owned(),
            aggregate_id: session.to_owned(),
            kind: kind.to_owned(),
            data,
            durable: true,
            version: 1,
            created,
        })
        .await
        .expect("append event");
}

pub(crate) async fn seed_policy(
    store: &Store,
    id: &str,
    session: &str,
    reason: &str,
    tool: Option<&str>,
    created: i64,
) {
    store
        .insert_policy_denied(PolicyDeniedRow {
            id: id.to_owned(),
            mission_id: None,
            session_id: session.to_owned(),
            actor_agent: Some("engineer".to_owned()),
            tool_call_id: None,
            tool: tool.map(str::to_owned),
            action: "process.exec".to_owned(),
            resource: "rg foo".to_owned(),
            reason_code: reason.to_owned(),
            alternative_json: Some(
                json!({"kind":"tool","description":"Use code_intel","tool":"code_intel"})
                    .to_string(),
            ),
            source: "capability_profile".to_owned(),
            message: "denied".to_owned(),
            created,
        })
        .await
        .expect("policy denial");
}

pub(crate) async fn seed_mission(store: &Store, id: &str, root: &str, created: i64) {
    store
        .create_mission(
            NewMission {
                id: id.to_owned(),
                root_session_id: root.to_owned(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "audit".to_owned(),
                constraints: Vec::new(),
                capability_profile: json!({"version": 1, "grants": []}),
                budget: json!({}),
                created,
            },
            NewMissionEvent {
                id: format!("evt_mission_{id}"),
                kind: "mission.created".to_owned(),
                created,
                session_id: Some(root.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data: json!({
                    "missionID": id,
                    "rootSessionID": root,
                    "status": "active",
                    "objective": "audit",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {}
                }),
            },
        )
        .await
        .expect("mission");
}

pub(crate) async fn seed_mission_event(
    store: &Store,
    mission: &str,
    id: &str,
    kind: &str,
    session: &str,
    created: i64,
    data: Value,
) {
    store
        .append_mission_event(
            mission,
            NewMissionEvent {
                id: id.to_owned(),
                kind: kind.to_owned(),
                created,
                session_id: Some(session.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data,
            },
        )
        .await
        .expect("mission event");
}

pub(crate) async fn seed_repair(store: &Store, id: &str, root: &str, kind: &str, created: i64) {
    store
        .record_repair(NewRepair {
            id: id.to_owned(),
            root_id: root.to_owned(),
            target_id: "call_1".to_owned(),
            kind: kind.to_owned(),
            reason: "audit".to_owned(),
            args_hash: "h".to_owned(),
            attempt: 1,
            time_created: created,
        })
        .await
        .expect("repair");
}

pub(crate) async fn seed_job(
    store: &Store,
    id: &str,
    session: &str,
    state: &str,
    queued: i64,
    waited: Option<i64>,
) {
    let mut value = json!({
        "id": id,
        "kind": "command",
        "lane": "cargo:audit",
        "queuedMs": queued,
        "state": {"state": state},
        "notifySessionId": session,
    });
    if let Some(waited) = waited {
        value["startedMs"] = json!(queued + waited);
    }
    store.save_job(&value).await.expect("job");
}

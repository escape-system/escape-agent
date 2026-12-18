use escape_store::{MissionRow, NewEvent, NewMission, NewMissionEvent, Store};
use serde_json::{Value, json};

pub(super) fn new_mission(
    id: &str,
    root_session_id: &str,
    status: &str,
    created: i64,
) -> NewMission {
    NewMission {
        id: id.to_owned(),
        root_session_id: root_session_id.to_owned(),
        parent_mission_id: None,
        status: status.to_owned(),
        objective: format!("objective for {id}"),
        constraints: vec!["no unsafe".to_owned()],
        capability_profile: json!({"version": 1, "grants": [{"action": "fs.read"}]}),
        budget: json!({"maxSteps": 40}),
        created,
    }
}

pub(super) fn created_event_id(id: &str) -> String {
    format!("evt_created_{id}")
}

pub(super) fn mission_event(id: &str, kind: &str, created: i64, data: Value) -> NewMissionEvent {
    NewMissionEvent {
        id: id.to_owned(),
        kind: kind.to_owned(),
        created,
        session_id: None,
        actor_session_id: None,
        repo_root: None,
        snapshot_hash: None,
        data,
    }
}

pub(super) fn mission_created_payload(id: &str, root_session_id: &str) -> Value {
    json!({
        "missionID": id,
        "rootSessionID": root_session_id,
        "status": "active",
        "objective": format!("objective for {id}"),
        "constraints": ["no unsafe"],
        "capabilityProfile": {"version": 1, "grants": [{"action": "fs.read"}]},
        "budget": {"maxSteps": 40}
    })
}

pub(super) async fn seed_mission(
    store: &Store,
    id: &str,
    root_session_id: &str,
    created: i64,
) -> MissionRow {
    store
        .create_mission(
            new_mission(id, root_session_id, "active", created),
            mission_event(
                &created_event_id(id),
                "mission.created",
                created,
                mission_created_payload(id, root_session_id),
            ),
        )
        .await
        .expect("create mission")
}

pub(super) async fn append_durable(
    store: &Store,
    id: &str,
    aggregate: &str,
    kind: &str,
    data: Value,
    created: i64,
) {
    store
        .append_event(NewEvent {
            id: id.to_owned(),
            aggregate_id: aggregate.to_owned(),
            kind: kind.to_owned(),
            data,
            durable: true,
            version: 1,
            created,
        })
        .await
        .expect("append durable event");
}

pub(super) async fn seed_child_session(store: &Store, child: &str, parent: &str) {
    store
        .create_session(super::child_session(child, parent, 500))
        .await
        .expect("create child session");
}

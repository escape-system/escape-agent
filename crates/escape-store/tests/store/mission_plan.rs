use escape_store::{NewPlanNode, Store, StoreError};
use escape_types::PlanNodeStatus;
use serde_json::json;

use super::mission_support::{mission_event, new_mission, seed_mission};
use super::seed_session;

fn node(id: &str, mission_id: &str, title: &str, status: &str, deps: &[&str]) -> NewPlanNode {
    NewPlanNode {
        id: id.to_owned(),
        mission_id: mission_id.to_owned(),
        title: title.to_owned(),
        status: status.to_owned(),
        depends_on: deps.iter().map(|dep| (*dep).to_owned()).collect(),
        owner_session_id: None,
        parent_id: None,
        created: None,
    }
}

#[tokio::test]
async fn plan_nodes_upsert_dag_and_status_changes() {
    let store = Store::open_memory().await.expect("memory store");
    seed_mission(&store, "mis_1", "ses_root", 1_000).await;

    let mut first = node("pln_a", "mis_1", "Root task", "pending", &[]);
    first.owner_session_id = Some("ses_child".to_owned());
    let a = store
        .upsert_plan_node(first, "evt_pln_a", 2_000)
        .await
        .expect("upsert a");
    assert_eq!(a.id, "pln_a");
    assert_eq!(a.mission_id, "mis_1");
    assert_eq!(a.title, "Root task");
    assert_eq!(a.status, "pending");
    assert!(a.depends_on.is_empty());
    assert_eq!(a.owner_session_id.as_deref(), Some("ses_child"));
    assert_eq!(a.parent_id, None);
    assert_eq!(a.created, 2_000);
    assert_eq!(a.updated, 2_000);

    let b = store
        .upsert_plan_node(
            node("pln_b", "mis_1", "Child task", "ready", &["pln_a"]),
            "evt_pln_b",
            2_100,
        )
        .await
        .expect("upsert b");
    assert_eq!(b.depends_on, vec!["pln_a".to_owned()]);
    assert_eq!(b.status, "ready");

    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(
        events
            .iter()
            .map(|event| (event.seq, event.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, "mission.created"),
            (2, "plan.node.upserted"),
            (3, "plan.node.upserted")
        ]
    );
    assert_eq!(events[1].id, "evt_pln_a");
    assert_eq!(
        events[1].data,
        json!({
            "missionID": "mis_1",
            "nodeID": "pln_a",
            "title": "Root task",
            "status": "pending",
            "dependsOn": [],
            "ownerSessionID": "ses_child"
        })
    );
    assert!(!events[1].data.to_string().contains("null"));

    let updated_a = store
        .upsert_plan_node(
            node("pln_a", "mis_1", "Root task v2", "in_progress", &[]),
            "evt_pln_a2",
            2_200,
        )
        .await
        .expect("update a");
    assert_eq!(updated_a.title, "Root task v2");
    assert_eq!(updated_a.status, "in_progress");
    assert_eq!(
        updated_a.owner_session_id, None,
        "upsert replaces optional fields"
    );
    assert_eq!(updated_a.created, 2_000, "creation time is preserved");
    assert_eq!(updated_a.updated, 2_200);
    assert_eq!(
        store
            .mission_events("mis_1", 0, 0)
            .await
            .expect("events")
            .len(),
        4
    );

    let self_cycle = store
        .upsert_plan_node(
            node("pln_self", "mis_1", "Self", "pending", &["pln_self"]),
            "evt_self",
            2_300,
        )
        .await
        .expect_err("self dependency rejected");
    assert!(
        matches!(self_cycle, StoreError::Invalid(_)),
        "{self_cycle:?}"
    );
    assert_eq!(
        store.list_plan_nodes("mis_1").await.expect("nodes").len(),
        2,
        "rejected node must not be inserted"
    );
    assert_eq!(
        store
            .mission_events("mis_1", 0, 0)
            .await
            .expect("events")
            .len(),
        4,
        "rejected cycle must not append an event"
    );

    let two_cycle = store
        .upsert_plan_node(
            node("pln_a", "mis_1", "Cycle", "in_progress", &["pln_b"]),
            "evt_cycle",
            2_350,
        )
        .await
        .expect_err("two-node cycle rejected");
    assert!(matches!(two_cycle, StoreError::Invalid(_)));
    let intact = store
        .list_plan_nodes("mis_1")
        .await
        .expect("nodes")
        .into_iter()
        .find(|row| row.id == "pln_a")
        .expect("pln_a");
    assert_eq!(
        intact.title, "Root task v2",
        "rejected cycle rolls back row update"
    );
    assert!(intact.depends_on.is_empty());

    let c = store
        .upsert_plan_node(
            node("pln_c", "mis_1", "Final", "pending", &["pln_a", "pln_b"]),
            "evt_pln_c",
            2_400,
        )
        .await
        .expect("diamond/chain node");
    assert_eq!(c.depends_on, vec!["pln_a".to_owned(), "pln_b".to_owned()]);
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 5);
    assert_eq!(events[4].seq, 5);

    let done_b = store
        .set_plan_node_status(
            "mis_1",
            "pln_b",
            PlanNodeStatus::Done,
            "evt_status_b",
            2_500,
        )
        .await
        .expect("set done");
    assert_eq!(done_b.status, "done");
    assert_eq!(done_b.created, 2_100);
    assert_eq!(done_b.updated, 2_500);
    let done_a = store
        .set_plan_node_status(
            "mis_1",
            "pln_a",
            PlanNodeStatus::Done,
            "evt_status_a",
            2_600,
        )
        .await
        .expect("set done a");
    assert_eq!(done_a.status, "done");
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 7);
    assert_eq!(events[5].kind, "plan.node.status.changed");
    assert_eq!(
        events[5].data,
        json!({"missionID": "mis_1", "nodeID": "pln_b", "status": "done"})
    );
    assert_eq!(events[6].seq, 7);
    assert_eq!(events[6].data["nodeID"], "pln_a");

    let missing = store
        .set_plan_node_status(
            "mis_1",
            "pln_missing",
            PlanNodeStatus::Done,
            "evt_missing",
            2_700,
        )
        .await
        .expect_err("missing node");
    assert!(matches!(missing, StoreError::NotFound(_)));
    let wrong_mission = store
        .set_plan_node_status(
            "mis_other",
            "pln_a",
            PlanNodeStatus::Done,
            "evt_wrong",
            2_700,
        )
        .await
        .expect_err("wrong mission");
    assert!(matches!(wrong_mission, StoreError::NotFound(_)));

    let duplicate_event = store
        .set_plan_node_status(
            "mis_1",
            "pln_b",
            PlanNodeStatus::Cancelled,
            "evt_status_a",
            2_800,
        )
        .await
        .expect_err("duplicate event id");
    assert!(matches!(duplicate_event, StoreError::Conflict(_)));
    let b_after = store
        .list_plan_nodes("mis_1")
        .await
        .expect("nodes")
        .into_iter()
        .find(|row| row.id == "pln_b")
        .expect("pln_b");
    assert_eq!(
        b_after.status, "done",
        "duplicate event rolls back status update"
    );
    assert_eq!(b_after.updated, 2_500);
    assert_eq!(
        store
            .mission_events("mis_1", 0, 0)
            .await
            .expect("events")
            .len(),
        7
    );

    let dup_upsert = store
        .upsert_plan_node(
            node("pln_d", "mis_1", "D", "pending", &[]),
            "evt_pln_a",
            2_900,
        )
        .await
        .expect_err("duplicate upsert event");
    assert!(matches!(dup_upsert, StoreError::Conflict(_)));
    let nodes = store.list_plan_nodes("mis_1").await.expect("nodes");
    assert_eq!(
        nodes.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["pln_a", "pln_b", "pln_c"],
        "creation order and rejected upsert rollback"
    );

    let bad_status = store
        .upsert_plan_node(
            node("pln_bad", "mis_1", "Bad", "bogus", &[]),
            "evt_bad",
            3_000,
        )
        .await
        .expect_err("invalid status");
    assert!(matches!(bad_status, StoreError::Invalid(_)));

    seed_session(&store, "ses_other").await;
    store
        .create_mission(
            new_mission("mis_2", "ses_other", "paused", 3_100),
            mission_event(
                "evt_mis_2",
                "mission.created",
                3_100,
                json!({
                    "missionID": "mis_2",
                    "rootSessionID": "ses_other",
                    "status": "paused",
                    "objective": "other",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {}
                }),
            ),
        )
        .await
        .expect("second mission");
    let foreign = store
        .upsert_plan_node(
            node("pln_a", "mis_2", "Foreign", "pending", &[]),
            "evt_foreign",
            3_200,
        )
        .await
        .expect_err("node id belongs to another mission");
    assert!(matches!(foreign, StoreError::Conflict(_)));
    assert!(
        store
            .list_plan_nodes("mis_missing")
            .await
            .expect("missing")
            .is_empty()
    );
}

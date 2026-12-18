//! Mission plan DAG service tests: validated acyclic upsert, status updates,
//! list order and manual checkpoint snapshot (`docs/34` §5.1.1, §9.3).

use std::sync::Arc;

use escape_runtime::RuntimeError;
use escape_store::{MissionEventRow, MissionRow, StoreError};
use escape_types::PlanNodeStatus;
use serde_json::json;

use crate::support::*;

async fn events(harness: &Harness, mission_id: &str) -> Vec<MissionEventRow> {
    harness
        .store
        .mission_events(mission_id, 0, 200)
        .await
        .expect("mission events")
}

fn assert_dense(events: &[MissionEventRow]) {
    for (index, event) in events.iter().enumerate() {
        assert_eq!(
            event.seq,
            i64::try_from(index + 1).expect("seq fits"),
            "mission_event seq must be dense"
        );
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn plan_nodes_form_a_validated_dag() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("plan dag"))
        .await
        .expect("mission");
    let node = |id: &str, title: &str, depends_on: Vec<&str>| escape_store::NewPlanNode {
        id: id.to_owned(),
        mission_id: mission.id.clone(),
        title: title.to_owned(),
        status: PlanNodeStatus::Pending.as_str().to_owned(),
        depends_on: depends_on.into_iter().map(str::to_owned).collect(),
        owner_session_id: None,
        parent_id: None,
        created: None,
    };
    harness
        .runtime
        .upsert_plan_node(node("pln_root", "Root", vec![]))
        .await
        .expect("root");
    harness
        .runtime
        .upsert_plan_node(node("pln_a", "A", vec!["pln_root"]))
        .await
        .expect("a");
    let b = harness
        .runtime
        .upsert_plan_node(node("pln_b", "B", vec!["pln_a"]))
        .await
        .expect("b");
    assert_eq!(b.depends_on, vec!["pln_a".to_owned()]);
    let in_progress = harness
        .runtime
        .set_plan_node_status(&mission.id, "pln_a", PlanNodeStatus::InProgress)
        .await
        .expect("status");
    assert_eq!(in_progress.status, "in_progress");
    let listed = harness
        .runtime
        .list_plan_nodes(&mission.id)
        .await
        .expect("list");
    assert_eq!(
        listed.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["pln_root", "pln_a", "pln_b"]
    );
    assert_eq!(
        harness
            .runtime
            .list_plan_nodes(&mission.id)
            .await
            .expect("list")
            .iter()
            .find(|row| row.id == "pln_root")
            .expect("root row")
            .status,
        "pending"
    );
    // Cycle: pln_root -> pln_b -> pln_a -> pln_root.
    let err = harness
        .runtime
        .upsert_plan_node(node("pln_root", "Root", vec!["pln_b"]))
        .await
        .expect_err("cycle rejected");
    assert!(matches!(err, RuntimeError::Store(StoreError::Invalid(_))));
    let err = harness
        .runtime
        .upsert_plan_node(node("pln_self", "Self", vec!["pln_self"]))
        .await
        .expect_err("self dependency rejected");
    assert!(matches!(err, RuntimeError::Store(StoreError::Invalid(_))));
    let err = harness
        .runtime
        .set_plan_node_status(&mission.id, "pln_missing", PlanNodeStatus::Done)
        .await
        .expect_err("missing node");
    assert!(matches!(err, RuntimeError::Store(StoreError::NotFound(_))));

    let ledger = events(&harness, &mission.id).await;
    assert_dense(&ledger);
    let kinds: Vec<&str> = ledger.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| **kind == "plan.node.upserted")
            .count(),
        3
    );
    assert!(kinds.contains(&"plan.node.status.changed"));
    let checkpoint = harness
        .runtime
        .mission_checkpoint(&harness.session, "manual", Some(7))
        .await
        .expect("manual checkpoint")
        .expect("mission exists");
    let stored = harness
        .store
        .checkpoints_for_session(&harness.session, 40)
        .await
        .expect("checkpoints")
        .into_iter()
        .find(|row| row.id == checkpoint.id.as_str())
        .expect("checkpoint row");
    assert_eq!(stored.trigger, "manual");
    assert_eq!(stored.step, Some(7));
    assert_eq!(stored.mission_id, mission.id);
    assert_eq!(stored.state["plan"]["currentNodeID"], "pln_a");
    assert_eq!(stored.state["lastCommittedStep"], 7);
    let _: MissionRow = harness
        .store
        .get_mission(&mission.id)
        .await
        .expect("get")
        .expect("row");
}

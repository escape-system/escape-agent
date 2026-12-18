//! Goal-store adapter round-trip for the observer snapshot.

use std::sync::Arc;

use escape_observer::{GoalSnapshot, GoalStatus, GoalStore};
use escape_runtime::StoreGoalStore;
use escape_store::NewGoal;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn goal_store_round_trips_a_snapshot() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_test".to_owned(),
            root_id: harness.session.clone(),
            objective: "ship the observer".to_owned(),
            criteria: vec!["strips settle".to_owned(), "goals persist".to_owned()],
            model: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("goal");

    let adapter = StoreGoalStore::new(Arc::clone(&harness.store));
    let snapshot: GoalSnapshot = adapter
        .load(&harness.session)
        .await
        .expect("load")
        .expect("goal exists");
    assert_eq!(snapshot.id, "gol_test");
    assert_eq!(snapshot.objective, "ship the observer");
    assert_eq!(snapshot.total, 2);
    assert_eq!(snapshot.done, 0);
    assert_eq!(snapshot.criteria.len(), 2);
    assert_eq!(snapshot.status, GoalStatus::Active);

    let mut done = snapshot;
    done.status = GoalStatus::Done;
    done.evidence = vec!["msg_one".to_owned(), "msg_two".to_owned()];
    done.last_progress_ms = escape_types::now_millis();
    adapter.save(&done).await.expect("save");

    let raw = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("raw")
        .expect("goal exists");
    assert_eq!(raw["status"], "done");
    assert_eq!(raw["evidence"], json!(["msg_one", "msg_two"]));
    let reloaded = adapter
        .load(&harness.session)
        .await
        .expect("reload")
        .expect("goal exists");
    assert_eq!(reloaded.status, GoalStatus::Done);
    assert_eq!(reloaded.done, 2);
}

use escape_store::{GoalPatch, Store, StoreError};
use serde_json::json;

use super::goal;

#[tokio::test]
async fn goals_lifecycle_and_active_conflict() {
    let store = Store::open_memory().await.expect("store");
    let created = store
        .set_goal(goal("gol_1", 1_000))
        .await
        .expect("set goal");
    assert_eq!(created["id"], "gol_1");
    assert_eq!(created["rootID"], "ses_root");
    assert_eq!(created["status"], "active");
    assert_eq!(created["rounds"], 0);
    assert_eq!(created["stalls"], 0);
    assert_eq!(created["evidence"], json!([]));
    assert_eq!(created["criteria"], json!(["tests pass", "docs updated"]));
    // `done`/`total` are derived, emitted as integers: nothing is done while
    // the goal is active, and `total` counts the criteria.
    assert!(created["done"].is_u64());
    assert!(created["total"].is_u64());
    assert_eq!(created["done"], json!(0));
    assert_eq!(created["total"], json!(2));
    assert_eq!(created["model"], "anthropic/claude");
    assert_eq!(created["time"]["created"], 1_000);

    let conflict = store.set_goal(goal("gol_other", 1_500)).await;
    assert!(matches!(conflict, Err(StoreError::Conflict(_))));

    let updated = store
        .update_goal(
            "gol_1",
            GoalPatch {
                status: Some("paused".to_owned()),
                rounds: Some(2),
                stalls: Some(1),
                last_progress: Some(1_400),
                evidence: Some(vec!["call_1".to_owned()]),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("update")
        .expect("goal exists");
    assert_eq!(updated["status"], "paused");
    assert_eq!(updated["rounds"], 2);
    assert_eq!(updated["stalls"], 1);
    assert_eq!(updated["lastProgress"], 1_400);
    assert_eq!(updated["evidence"], json!(["call_1"]));

    let current = store
        .get_goal("ses_root")
        .await
        .expect("get")
        .expect("goal");
    assert_eq!(current["id"], "gol_1");

    let second = store.set_goal(goal("gol_2", 2_000)).await.expect("second");
    assert_eq!(second["status"], "active");
    let current = store
        .get_goal("ses_root")
        .await
        .expect("get")
        .expect("goal");
    assert_eq!(current["id"], "gol_2");

    let reactivate = store
        .update_goal(
            "gol_1",
            GoalPatch {
                status: Some("active".to_owned()),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(reactivate, Err(StoreError::Conflict(_))));

    let goals = store.list_goals("ses_root").await.expect("list");
    assert_eq!(goals.len(), 2);
    assert_eq!(goals[0]["id"], "gol_2");
    assert!(
        store
            .get_goal("ses_missing")
            .await
            .expect("get missing")
            .is_none()
    );
    assert!(
        store
            .update_goal("gol_missing", GoalPatch::default())
            .await
            .expect("update missing")
            .is_none()
    );
    assert!(
        store
            .update_goal("gol_2", GoalPatch::default())
            .await
            .expect("touch")
            .is_some()
    );
}

#[tokio::test]
async fn accepted_goal_reports_derived_done_and_total() {
    let store = Store::open_memory().await.expect("store");
    store.set_goal(goal("gol_1", 1_000)).await.expect("goal");
    let paused = store
        .update_goal(
            "gol_1",
            GoalPatch {
                status: Some("paused".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("pause")
        .expect("goal exists");
    assert_eq!(paused["done"], json!(0), "a paused goal claims no progress");
    assert_eq!(paused["total"], json!(2));

    // Accepting the goal is the only way criteria count as done: the row is
    // still the same one and `total` does not move, but `done` becomes `total`.
    let accepted = store
        .update_goal(
            "gol_1",
            GoalPatch {
                status: Some("done".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("accept")
        .expect("goal exists");
    assert_eq!(accepted["status"], "done");
    assert_eq!(accepted["done"], json!(2));
    assert_eq!(accepted["total"], json!(2));

    // `get_goal` and the `list_goals` projection derive the same fields.
    let current = store
        .get_goal("ses_root")
        .await
        .expect("get")
        .expect("goal");
    assert_eq!(current["done"], json!(2));
    assert_eq!(current["total"], json!(2));
    let goals = store.list_goals("ses_root").await.expect("list accepted");
    assert_eq!(goals[0]["done"], json!(2));
    assert_eq!(goals[0]["total"], json!(2));
}

#[tokio::test]
async fn goal_wait_clocks_persist_across_reopen_and_clear_on_null() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("goals_wait.db");
    let store = Store::open(&path).await.expect("open");
    store
        .set_goal(goal("gol_wait", 1_000))
        .await
        .expect("set goal");
    let patched = store
        .update_goal(
            "gol_wait",
            GoalPatch {
                wait_started_ms: Some(Some(10_000)),
                wait_until_ms: Some(Some(45_000)),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("update wait")
        .expect("goal exists");
    assert_eq!(patched["waitStartedMs"], json!(10_000));
    assert_eq!(patched["waitUntilMs"], json!(45_000));
    drop(store);

    let reopened = Store::open(&path).await.expect("reopen");
    let reloaded = reopened
        .get_goal("ses_root")
        .await
        .expect("get_goal")
        .expect("goal after reopen");
    assert_eq!(reloaded["waitStartedMs"], json!(10_000));
    assert_eq!(reloaded["waitUntilMs"], json!(45_000));

    let cleared = reopened
        .update_goal(
            "gol_wait",
            GoalPatch {
                wait_started_ms: Some(None),
                wait_until_ms: Some(None),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("clear wait")
        .expect("goal exists");
    assert!(cleared.get("waitStartedMs").is_none());
    assert!(cleared.get("waitUntilMs").is_none());
}

use escape_store::{GoalPatch, Store, StoreError};
use tempfile::TempDir;

use super::{goal, observation, repair, session};

#[tokio::test]
async fn observations_record_settle_and_list() {
    let store = Store::open_memory().await.expect("store");
    store
        .record_observation(observation("obs_1", 1_000))
        .await
        .expect("record");

    let listed = store.list_observations("ses_root", 10).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], "obs_1");
    assert_eq!(listed[0]["rootID"], "ses_root");
    assert_eq!(listed[0]["sessionID"], "ses_root");
    assert_eq!(listed[0]["toolCallID"], "call_obs_1");
    assert_eq!(listed[0]["expectSeconds"], 90);
    assert_eq!(listed[0]["interveneSeconds"], 150);
    assert_eq!(listed[0]["state"], "running");
    assert_eq!(listed[0]["synthetic"], false);
    assert!(listed[0].get("settled").is_none());

    assert!(
        store
            .settle_observation("obs_1", "ok", Some("exit 0"), 2_000)
            .await
            .expect("settle")
    );
    assert!(
        !store
            .settle_observation("obs_1", "error", None, 3_000)
            .await
            .expect("second settle")
    );
    let settled = store
        .list_observations("ses_root", 10)
        .await
        .expect("list settled");
    assert_eq!(settled[0]["state"], "ok");
    assert_eq!(settled[0]["outcome"], "exit 0");
    assert_eq!(settled[0]["settled"], 2_000);

    let mut synthetic = observation("obs_2", 3_000);
    synthetic.synthetic = true;
    synthetic.parent_call = Some("call_0".to_owned());
    store
        .record_observation(synthetic)
        .await
        .expect("synthetic");
    let latest = store
        .list_observations("ses_root", 1)
        .await
        .expect("limited");
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0]["id"], "obs_2");
    assert_eq!(latest[0]["synthetic"], true);
    assert_eq!(latest[0]["parentCall"], "call_0");

    let duplicate = store.record_observation(observation("obs_1", 4_000)).await;
    assert!(matches!(duplicate, Err(StoreError::Conflict(_))));
    assert!(
        !store
            .settle_observation("obs_missing", "ok", None, 5_000)
            .await
            .expect("settle missing")
    );
}

#[tokio::test]
async fn repairs_record_and_list() {
    let store = Store::open_memory().await.expect("store");
    store
        .record_repair(repair("rep_1", 1_000))
        .await
        .expect("first");
    store
        .record_repair(repair("rep_2", 2_000))
        .await
        .expect("second");

    let listed = store.list_repairs("ses_root", 10).await.expect("list");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["id"], "rep_2");
    assert_eq!(listed[0]["rootID"], "ses_root");
    assert_eq!(listed[0]["targetID"], "ses_root");
    assert_eq!(listed[0]["kind"], "retry_tool");
    assert_eq!(listed[0]["reason"], "timed out");
    assert_eq!(listed[0]["argsHash"], "abc123");
    assert_eq!(listed[0]["attempt"], 1);
    assert_eq!(listed[0]["time"]["created"], 2_000);

    let limited = store.list_repairs("ses_root", 1).await.expect("limited");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0]["id"], "rep_2");
    assert!(
        store
            .list_repairs("ses_other", 10)
            .await
            .expect("empty")
            .is_empty()
    );

    let duplicate = store.record_repair(repair("rep_1", 3_000)).await;
    assert!(matches!(duplicate, Err(StoreError::Conflict(_))));
}

#[tokio::test]
async fn agentic_rows_survive_reopen() {
    let directory = TempDir::new().expect("temp dir");
    let path = directory.path().join("agentic.db");
    let store = Store::open(&path).await.expect("open");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");
    store.set_goal(goal("gol_1", 1_000)).await.expect("goal");
    store
        .update_goal(
            "gol_1",
            GoalPatch {
                rounds: Some(3),
                ..Default::default()
            },
        )
        .await
        .expect("update");
    store
        .record_observation(observation("obs_1", 1_000))
        .await
        .expect("observation");
    store
        .record_repair(repair("rep_1", 1_000))
        .await
        .expect("repair");
    drop(store);

    let reopened = Store::open(&path).await.expect("reopen");
    assert_eq!(
        reopened
            .session_node("ses_root")
            .await
            .expect("node")
            .expect("row")
            .id,
        "ses_root"
    );
    let goal = reopened
        .get_goal("ses_root")
        .await
        .expect("goal")
        .expect("goal row");
    assert_eq!(goal["rounds"], 3);
    let observations = reopened
        .list_observations("ses_root", 10)
        .await
        .expect("observations");
    assert_eq!(observations[0]["state"], "running");
    assert!(
        reopened
            .settle_observation("obs_1", "ok", Some("ok"), 2_000)
            .await
            .expect("settle after reopen")
    );
    assert_eq!(
        reopened
            .list_repairs("ses_root", 10)
            .await
            .expect("repairs")
            .len(),
        1
    );
    assert_eq!(
        reopened.list_goals("ses_root").await.expect("goals").len(),
        1
    );
}

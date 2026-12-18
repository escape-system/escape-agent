use escape_store::Store;
use serde_json::json;

use super::audit_verify_usage::create_tree;

fn job(
    id: &str,
    lane: &str,
    state: &str,
    queued: i64,
    started: Option<i64>,
    notify: &str,
) -> serde_json::Value {
    let mut value = json!({
        "id": id,
        "kind": "command",
        "lane": lane,
        "queuedMs": queued,
        "state": {"state": state},
        "notifySessionId": notify,
        "ownerSession": notify,
    });
    if let Some(started) = started {
        value["startedMs"] = json!(started);
    }
    value
}

#[tokio::test]
async fn audit_jobs_states_lock_wait_p95_longest_and_since() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    let rows = [
        job("job_q", "cargo:a", "queued", 1_000, None, "ses_root"),
        job(
            "job_run",
            "cargo:a",
            "running",
            1_000,
            Some(5_000),
            "ses_child",
        ),
        job(
            "job_ok",
            "cargo:a",
            "succeeded",
            10_000,
            Some(100_000),
            "ses_root",
        ),
        job(
            "job_fail",
            "node:b",
            "failed",
            20_000,
            Some(120_000),
            "ses_root",
        ),
        job(
            "job_sched",
            "cargo:a",
            "scheduled",
            30_000,
            None,
            "ses_root",
        ),
        job(
            "job_dep",
            "cargo:a",
            "waiting_dep",
            30_000,
            None,
            "ses_root",
        ),
        job("job_held", "cargo:a", "held", 30_000, None, "ses_root"),
        job(
            "job_other",
            "cargo:a",
            "succeeded",
            1_000,
            Some(999_000),
            "ses_other",
        ),
    ];
    for value in rows {
        store.save_job(&value).await.expect("save job");
    }
    let tree_ids = vec!["ses_root".to_owned(), "ses_child".to_owned()];
    let audit = store.audit_jobs(&tree_ids, None).await.expect("jobs");
    assert_eq!(audit.queued, 4);
    assert_eq!(audit.running, 1);
    assert_eq!(audit.failed, 1);
    assert_eq!(audit.succeeded, 1);
    assert_eq!(audit.lock_wait_ms.total, 4_000 + 90_000 + 100_000);
    assert_eq!(audit.lock_wait_ms.max, 100_000);
    assert_eq!(audit.lock_wait_ms.p95, 100_000);
    let longest = audit.longest_wait.expect("longest");
    assert_eq!(longest.job_id, "job_fail");
    assert_eq!(longest.lane, "node:b");
    assert_eq!(longest.waited_ms, 100_000);
    let since = store
        .audit_jobs(&tree_ids, Some(9_500))
        .await
        .expect("since");
    assert_eq!(since.queued, 3);
    assert_eq!(since.succeeded, 1);
    assert_eq!(since.failed, 1);
    assert_eq!(since.lock_wait_ms.total, 190_000);
    let empty = store
        .audit_jobs(&["ses_none".to_owned()], None)
        .await
        .expect("empty");
    assert_eq!(empty, escape_types::JobAudit::default());
}

#[tokio::test]
async fn audit_jobs_p95_nearest_rank_over_twenty_waits() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    for index in 1..=20_i64 {
        store
            .save_job(&job(
                &format!("job_{index:02}"),
                "cargo:a",
                "succeeded",
                1_000,
                Some(1_000 + index * 100),
                "ses_root",
            ))
            .await
            .expect("job");
    }
    let audit = store
        .audit_jobs(&["ses_root".to_owned()], None)
        .await
        .expect("jobs");
    assert_eq!(audit.lock_wait_ms.total, 21_000);
    assert_eq!(audit.lock_wait_ms.max, 2_000);
    assert_eq!(audit.lock_wait_ms.p95, 1_900);
    assert_eq!(audit.longest_wait.expect("longest").waited_ms, 2_000);
}

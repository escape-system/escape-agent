use escape_store::Store;
use serde_json::json;

#[tokio::test]
async fn jobs_round_trip_and_merge_legacy_tickets() {
    let store = Store::open_memory().await.expect("memory store");

    // Seed a legacy lane_ticket row first.
    store
        .save_lane_ticket(&json!({
            "id": "tkt_3",
            "lane": "default",
            "command": "echo legacy",
            "cwd": "/tmp",
            "priority": 0,
            "state": { "state": "succeeded", "exit": 0 },
            "queuedMs": 100,
            "startedMs": 110,
            "finishedMs": 120
        }))
        .await
        .expect("save legacy");

    store
        .save_job(&json!({
            "id": "job_4",
            "kind": "restart",
            "lane": "restart",
            "command": "",
            "cwd": "/repo",
            "priority": 100,
            "notifySessionId": "ses_1",
            "notifyOnFinish": true,
            "prompt": "continue",
            "reason": "v0.5 upgrade",
            "state": { "state": "pending_restart" },
            "queuedMs": 200
        }))
        .await
        .expect("save restart job");

    let recent = store.jobs(10).await.expect("recent jobs");
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0]["id"], "job_4");
    assert_eq!(recent[0]["state"]["state"], "pending_restart");

    let all = store.jobs_all().await.expect("jobs_all");
    assert_eq!(all.len(), 2);
    assert!(all.iter().any(|j| j["id"] == "job_4"));
    assert!(all.iter().any(|j| j["id"] == "tkt_3"));

    // Protect terminal jobs that are still depended on by a waiting_dep job,
    // and clean finished rows from both `job` and legacy `lane_ticket`.
    store
        .save_job(&json!({
            "id": "job_5",
            "kind": "command",
            "lane": "cargo",
            "command": "echo done",
            "cwd": "/repo",
            "priority": 0,
            "state": { "state": "succeeded", "exit": 0 },
            "queuedMs": 300
        }))
        .await
        .expect("save terminal job");
    let deleted = store.delete_terminal_jobs(None).await.expect("cleanup");
    assert_eq!(deleted, 2);
    let after = store.jobs_all().await.expect("after cleanup");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["id"], "job_4");
}

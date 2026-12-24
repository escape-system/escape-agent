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

#[tokio::test]
async fn delete_terminal_jobs_protects_waiting_dep_and_held_targets_and_batches() {
    let store = Store::open_memory().await.expect("memory store");

    store
        .save_job(&json!({
            "id": "job_dep_wait",
            "kind": "command",
            "lane": "cargo",
            "command": "echo wait dep",
            "cwd": "/repo",
            "priority": 0,
            "state": { "state": "succeeded", "exit": 0 },
            "queuedMs": 10
        }))
        .await
        .expect("save wait dep");
    store
        .save_job(&json!({
            "id": "job_dep_held",
            "kind": "command",
            "lane": "cargo",
            "command": "echo held dep",
            "cwd": "/repo",
            "priority": 0,
            "state": { "state": "succeeded", "exit": 0 },
            "queuedMs": 20
        }))
        .await
        .expect("save held dep");
    store
        .save_job(&json!({
            "id": "job_waiter",
            "kind": "command",
            "lane": "cargo",
            "command": "echo waiter",
            "cwd": "/repo",
            "priority": 0,
            "dependsOn": ["job_dep_wait"],
            "state": { "state": "waiting_dep", "dependsOn": ["job_dep_wait"] },
            "queuedMs": 30
        }))
        .await
        .expect("save waiter");
    store
        .save_job(&json!({
            "id": "job_holder",
            "kind": "command",
            "lane": "cargo",
            "command": "echo holder",
            "cwd": "/repo",
            "priority": 0,
            "dependsOn": ["job_dep_held"],
            "state": { "state": "held" },
            "queuedMs": 40
        }))
        .await
        .expect("save holder");

    // Seed > 500 deletable terminal rows to exercise chunked batch deletes.
    for i in 0..505 {
        store
            .save_job(&json!({
                "id": format!("job_old_{i}"),
                "kind": "command",
                "lane": "cargo",
                "command": "echo old",
                "cwd": "/repo",
                "priority": 0,
                "state": { "state": "succeeded", "exit": 0 },
                "queuedMs": 50
            }))
            .await
            .expect("save old terminal");
    }

    let pruned = store
        .delete_terminal_jobs_older_than(100)
        .await
        .expect("prune older than");
    assert_eq!(pruned, 505);

    let remaining = store.jobs_all().await.expect("remaining");
    let remaining_ids: Vec<&str> = remaining.iter().filter_map(|j| j["id"].as_str()).collect();
    assert!(remaining_ids.contains(&"job_dep_wait"));
    assert!(remaining_ids.contains(&"job_dep_held"));
    assert!(remaining_ids.contains(&"job_waiter"));
    assert!(remaining_ids.contains(&"job_holder"));

    // Lane-scoped cleanup also respects held and waiting_dep dependencies.
    let deleted = store
        .delete_terminal_jobs(Some("cargo"))
        .await
        .expect("delete lane");
    assert_eq!(deleted, 0);
}

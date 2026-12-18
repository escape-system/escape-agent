use escape_store::{NewEvent, Store, StoreError};
use serde_json::json;
use tempfile::TempDir;

use super::verification_ledger_support::append_event;

#[tokio::test]
async fn verification_events_project_and_filter_rows() {
    let store = Store::open_memory().await.expect("memory store");
    append_event(
        &store,
        "evt_v1",
        "ses_a",
        "verification.recorded",
        json!({
            "sessionID": "ses_a",
            "id": "ver_1",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:1",
            "scope": "root",
            "command": "cargo test",
            "recipeID": "unit",
            "jobID": "job_1",
            "toolCallID": "call_1",
            "source": "job",
            "status": "passed",
            "exitCode": 0,
            "durationMs": 1234
        }),
        1_000,
    )
    .await;
    append_event(
        &store,
        "evt_v2",
        "ses_b",
        "verification.recorded",
        json!({
            "sessionID": "ses_b",
            "id": "ver_2",
            "repoRoot": "/repo/b",
            "snapshotHash": "sha:2",
            "scope": "subtree",
            "paths": ["src"],
            "command": "flock .lock cargo test",
            "source": "shell",
            "status": "failed",
            "exitCode": 101,
            "failureSignature": "test-failure"
        }),
        2_000,
    )
    .await;
    append_event(
        &store,
        "evt_v3",
        "ses_a",
        "verification.recorded",
        json!({
            "sessionID": "ses_a",
            "id": "ver_3",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:2",
            "scope": "paths",
            "paths": ["a.rs", "b.rs"],
            "command": "cargo test -- a",
            "source": "recipe",
            "status": "timeout",
            "missionID": "mis_forward"
        }),
        3_000,
    )
    .await;

    let all = store
        .list_verifications(None, None, None, 0)
        .await
        .expect("all rows");
    assert_eq!(
        all.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["ver_3", "ver_2", "ver_1"]
    );

    let row = all.iter().find(|row| row.id == "ver_1").expect("ver_1 row");
    assert_eq!(row.created, 1_000);
    assert_eq!(row.session_id, "ses_a");
    assert_eq!(row.repo_root, "/repo/a");
    assert_eq!(row.snapshot_hash, "sha:1");
    assert_eq!(row.scope, "root");
    assert_eq!(row.paths, None);
    assert_eq!(row.command, "cargo test");
    assert_eq!(row.recipe_id.as_deref(), Some("unit"));
    assert_eq!(row.job_id.as_deref(), Some("job_1"));
    assert_eq!(row.tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(row.source, "job");
    assert_eq!(row.status, "passed");
    assert_eq!(row.exit_code, Some(0));
    assert_eq!(row.duration_ms, Some(1234));
    assert_eq!(row.failure_signature, None);
    assert_eq!(row.event_id.as_deref(), Some("evt_v1"));
    assert_eq!(row.mission_id, None);

    let failed = all.iter().find(|row| row.id == "ver_2").expect("ver_2 row");
    assert_eq!(failed.paths, Some(vec!["src".to_owned()]));
    assert_eq!(failed.exit_code, Some(101));
    assert_eq!(failed.failure_signature.as_deref(), Some("test-failure"));

    let timeout = all.iter().find(|row| row.id == "ver_3").expect("ver_3 row");
    assert_eq!(
        timeout.paths,
        Some(vec!["a.rs".to_owned(), "b.rs".to_owned()])
    );
    assert_eq!(timeout.mission_id.as_deref(), Some("mis_forward"));

    let repo_a = store
        .list_verifications(Some("/repo/a"), None, None, 0)
        .await
        .expect("repo a rows");
    assert_eq!(
        repo_a.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["ver_3", "ver_1"]
    );
    let repo_a_snap_1 = store
        .list_verifications(Some("/repo/a"), Some("sha:1"), None, 0)
        .await
        .expect("repo a snapshot 1");
    assert_eq!(
        repo_a_snap_1
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ver_1"]
    );
    let session_b = store
        .list_verifications(None, None, Some("ses_b"), 0)
        .await
        .expect("session b");
    assert_eq!(
        session_b
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ver_2"]
    );
    let snap_2 = store
        .list_verifications(None, Some("sha:2"), None, 0)
        .await
        .expect("snapshot 2");
    assert_eq!(
        snap_2.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["ver_3", "ver_2"]
    );
    let limited = store
        .list_verifications(None, None, None, 1)
        .await
        .expect("limited");
    assert_eq!(
        limited
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ver_3"]
    );
    assert!(
        store
            .list_verifications(Some("/repo/missing"), None, None, 10)
            .await
            .expect("missing repo")
            .is_empty()
    );
}

#[tokio::test]
async fn verification_event_projection_is_idempotent_and_duplicate_event_conflicts() {
    let store = Store::open_memory().await.expect("memory store");
    let base = json!({
        "sessionID": "ses_a",
        "id": "ver_same",
        "repoRoot": "/repo/a",
        "snapshotHash": "sha:1",
        "scope": "root",
        "command": "cargo test",
        "source": "shell",
        "status": "passed"
    });
    append_event(
        &store,
        "evt_v1",
        "ses_a",
        "verification.recorded",
        base,
        100,
    )
    .await;
    append_event(
        &store,
        "evt_v2",
        "ses_a",
        "verification.recorded",
        json!({
            "sessionID": "ses_a",
            "id": "ver_same",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:1",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "failed",
            "exitCode": 1
        }),
        200,
    )
    .await;
    let rows = store
        .list_verifications(None, None, None, 0)
        .await
        .expect("rows");
    assert_eq!(rows.len(), 1, "projection replaces by verification id");
    assert_eq!(rows[0].event_id.as_deref(), Some("evt_v2"));
    assert_eq!(rows[0].status, "failed");
    assert_eq!(rows[0].created, 200);

    let error = store
        .append_event(NewEvent {
            id: "evt_v1".to_owned(),
            aggregate_id: "ses_a".to_owned(),
            kind: "verification.recorded".to_owned(),
            data: json!({
                "sessionID": "ses_a",
                "id": "ver_other",
                "repoRoot": "/repo/a",
                "snapshotHash": "sha:1",
                "scope": "root",
                "command": "cargo test",
                "source": "shell",
                "status": "passed"
            }),
            durable: true,
            version: 1,
            created: 300,
        })
        .await
        .expect_err("duplicate event id");
    assert!(matches!(error, StoreError::Conflict(_)), "got {error:?}");
    let rows = store
        .list_verifications(None, None, None, 0)
        .await
        .expect("rows after conflict");
    assert_eq!(rows.len(), 1, "conflicting append must not project");
    assert_eq!(rows[0].event_id.as_deref(), Some("evt_v2"));
}

#[tokio::test]
async fn nudge_events_upsert_and_bump_nudge_preserves_first_at() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("nudge.sqlite");
    {
        let store = Store::open(&path).await.expect("open store");
        append_event(
            &store,
            "evt_n1",
            "ses_a",
            "verification.nudge",
            json!({
                "sessionID": "ses_a",
                "repoRoot": "/repo",
                "snapshotHash": "sha:1",
                "blockerKey": "failed:tests",
                "count": 1
            }),
            100,
        )
        .await;
        assert_eq!(
            store
                .nudge_count("ses_a", "/repo", "sha:1", "failed:tests")
                .await
                .expect("count"),
            1
        );
        append_event(
            &store,
            "evt_n2",
            "ses_a",
            "verification.nudge",
            json!({
                "sessionID": "ses_a",
                "repoRoot": "/repo",
                "snapshotHash": "sha:1",
                "blockerKey": "failed:tests",
                "count": 2
            }),
            250,
        )
        .await;
        assert_eq!(
            store
                .nudge_count("ses_a", "/repo", "sha:1", "failed:tests")
                .await
                .expect("count"),
            2
        );
        assert_eq!(
            store
                .nudge_count("ses_a", "/repo", "sha:1", "other")
                .await
                .expect("absent count"),
            0
        );
        let bumped = store
            .bump_nudge("ses_a", "/repo", "sha:1", "failed:tests", 3, 500)
            .await
            .expect("bump");
        assert_eq!(bumped, 3);
        let fresh = store
            .bump_nudge("ses_a", "/repo", "sha:1", "new-blocker", 1, 400)
            .await
            .expect("fresh bump");
        assert_eq!(fresh, 1);
    }

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let row = |key: &str| -> (i64, i64, i64) {
        connection
            .query_row(
                "SELECT count, first_at, last_at FROM verify_nudge
                 WHERE session_id = 'ses_a' AND repo_root = '/repo'
                   AND snapshot_hash = 'sha:1' AND blocker_key = ?1",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("nudge row")
    };
    assert_eq!(
        row("failed:tests"),
        (3, 100, 500),
        "first_at preserved from first write, last_at updated by bump"
    );
    assert_eq!(
        row("new-blocker"),
        (1, 400, 400),
        "first bump seeds both timestamps"
    );

    let reopened = Store::open(&path).await.expect("reopen");
    assert_eq!(
        reopened
            .nudge_count("ses_a", "/repo", "sha:1", "failed:tests")
            .await
            .expect("count after reopen"),
        3
    );
}

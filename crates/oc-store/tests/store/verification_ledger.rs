use oc_store::{NewEvent, Store, StoreError, StoredCheckpoint};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::seed_session;

async fn append_event(
    store: &Store,
    id: &str,
    aggregate: &str,
    kind: &str,
    data: Value,
    created: i64,
) -> i64 {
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
        .expect("append event")
}

#[tokio::test]
async fn fresh_database_applies_0019_verification_ledger() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("fresh.sqlite");
    {
        let store = Store::open(&path).await.expect("open fresh store");
        seed_session(&store, "ses_fresh").await;
    }
    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0019_verification_ledger'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1, "0019 must be journaled on a fresh database");
    for table in [
        "verification_record",
        "verify_nudge",
        "mission_checkpoint",
        "mutation_record",
    ] {
        let count: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .expect("table probe");
        assert_eq!(count, 1, "table {table} must exist");
    }
    for index in [
        "verification_repo_snapshot",
        "verification_session_created",
        "verification_mission",
        "mission_checkpoint_mission_created",
        "mutation_mission_repo_created",
        "mutation_repo_snapshot",
    ] {
        let count: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [index],
                |row| row.get(0),
            )
            .expect("index probe");
        assert_eq!(count, 1, "index {index} must exist");
    }
}

#[tokio::test]
async fn database_at_0018_upgrades_to_0019_preserving_earlier_migrations() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("old.sqlite");
    let before_checksums: Vec<(String, String)>;
    {
        let store = Store::open(&path).await.expect("open store");
        seed_session(&store, "ses_pre_upgrade").await;
        store
            .append_event(NewEvent {
                id: "evt_pre".to_owned(),
                aggregate_id: "ses_pre_upgrade".to_owned(),
                kind: "session.renamed".to_owned(),
                data: json!({"sessionID": "ses_pre_upgrade", "title": "old"}),
                durable: true,
                version: 1,
                created: 500,
            })
            .await
            .expect("pre-upgrade event");
    }

    // Roll the database back to the pre-0019 shape.
    {
        let connection = rusqlite::Connection::open(&path).expect("raw connection");
        let mut statement = connection
            .prepare("SELECT id, checksum FROM migration WHERE id != '0019_verification_ledger' ORDER BY id")
            .expect("prepare checksum probe");
        before_checksums = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query checksums")
            .collect::<Result<Vec<_>, _>>()
            .expect("checksums");
        assert!(!before_checksums.is_empty());
        connection
            .execute_batch(
                "DROP TABLE IF EXISTS verification_record;
                 DROP TABLE IF EXISTS verify_nudge;
                 DROP TABLE IF EXISTS mission_checkpoint;
                 DROP TABLE IF EXISTS mutation_record;
                 DELETE FROM migration WHERE id = '0019_verification_ledger';",
            )
            .expect("roll back 0019");
        let present: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'verification_record'",
                [],
                |row| row.get(0),
            )
            .expect("table probe");
        assert_eq!(present, 0, "simulated old database must lack 0019 tables");
    }

    let store = Store::open(&path).await.expect("reopen migrates");
    append_event(
        &store,
        "evt_post",
        "ses_pre_upgrade",
        "verification.recorded",
        json!({
            "sessionID": "ses_pre_upgrade",
            "id": "ver_post",
            "repoRoot": "/work/repo",
            "snapshotHash": "sha256:post",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "passed"
        }),
        2_000,
    )
    .await;
    let rows = store
        .list_verifications(Some("/work/repo"), None, None, 0)
        .await
        .expect("list verifications after upgrade");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "ver_post");
    drop(store);

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0019_verification_ledger'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1, "0019 must be journaled after upgrade");
    let mut statement = connection
        .prepare(
            "SELECT id, checksum FROM migration WHERE id != '0019_verification_ledger' ORDER BY id",
        )
        .expect("prepare checksum probe");
    let after_checksums: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query checksums")
        .collect::<Result<Vec<_>, _>>()
        .expect("checksums");
    assert_eq!(
        after_checksums, before_checksums,
        "upgrading must not alter earlier migration checksums"
    );
}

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

#[tokio::test]
async fn checkpoint_events_project_and_queries() {
    let store = Store::open_memory().await.expect("memory store");
    append_event(
        &store,
        "evt_c1",
        "ses_1",
        "checkpoint.created",
        json!({
            "sessionID": "ses_1",
            "checkpointID": "chk_1",
            "trigger": "turn.settle",
            "state": {"schemaVersion": 1, "lastCommittedStep": 3}
        }),
        1_000,
    )
    .await;
    let latest = store
        .latest_checkpoint("ses_1")
        .await
        .expect("latest")
        .expect("checkpoint");
    assert_eq!(latest.id, "chk_1");
    assert_eq!(latest.mission_id, "ses_1", "session id is the P0 fallback");
    assert_eq!(latest.session_id, "ses_1");
    assert_eq!(latest.trigger, "turn.settle");
    assert_eq!(latest.step, None);
    assert_eq!(
        latest.state,
        json!({"schemaVersion": 1, "lastCommittedStep": 3})
    );
    assert_eq!(latest.created, 1_000);

    append_event(
        &store,
        "evt_c2",
        "ses_1",
        "checkpoint.created",
        json!({
            "sessionID": "ses_1",
            "checkpointID": "chk_2",
            "missionID": "mis_9",
            "trigger": "observer.repair",
            "step": 7,
            "state": {"schemaVersion": 1, "lastError": "silent tool"}
        }),
        2_000,
    )
    .await;
    let mission_latest = store
        .latest_checkpoint("mis_9")
        .await
        .expect("latest mission checkpoint")
        .expect("checkpoint");
    assert_eq!(mission_latest.id, "chk_2");
    assert_eq!(mission_latest.mission_id, "mis_9");
    assert_eq!(mission_latest.step, Some(7));
    assert_eq!(mission_latest.trigger, "observer.repair");

    let session_rows = store
        .checkpoints_for_session("ses_1", 0)
        .await
        .expect("session checkpoints");
    assert_eq!(
        session_rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["chk_2", "chk_1"]
    );
    let limited = store
        .checkpoints_for_session("ses_1", 1)
        .await
        .expect("limited checkpoints");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, "chk_2");
    assert!(
        store
            .checkpoints_for_session("ses_other", 5)
            .await
            .expect("other session")
            .is_empty()
    );

    store
        .insert_checkpoint(StoredCheckpoint {
            id: "chk_3".to_owned(),
            mission_id: "ses_1".to_owned(),
            session_id: "ses_1".to_owned(),
            trigger: "manual".to_owned(),
            step: Some(2),
            state: json!({"manual": true}),
            created: 1_500,
        })
        .await
        .expect("insert checkpoint");
    let latest_session = store
        .latest_checkpoint("ses_1")
        .await
        .expect("latest session checkpoint")
        .expect("checkpoint");
    assert_eq!(latest_session.id, "chk_3");
    assert_eq!(latest_session.step, Some(2));
    assert_eq!(latest_session.state, json!({"manual": true}));

    let duplicate = store
        .insert_checkpoint(StoredCheckpoint {
            id: "chk_3".to_owned(),
            mission_id: "ses_1".to_owned(),
            session_id: "ses_1".to_owned(),
            trigger: "manual".to_owned(),
            step: None,
            state: json!({}),
            created: 1_600,
        })
        .await
        .expect_err("duplicate checkpoint id");
    assert!(
        matches!(duplicate, StoreError::Conflict(_)),
        "{duplicate:?}"
    );

    let invalid = store
        .insert_checkpoint(StoredCheckpoint {
            id: "chk_4".to_owned(),
            mission_id: "ses_1".to_owned(),
            session_id: "ses_1".to_owned(),
            trigger: "  ".to_owned(),
            step: None,
            state: json!({}),
            created: 1_700,
        })
        .await
        .expect_err("empty trigger");
    assert!(matches!(invalid, StoreError::Invalid(_)), "{invalid:?}");

    // Replaying the same checkpoint id through the event log replaces the row.
    append_event(
        &store,
        "evt_c3",
        "ses_1",
        "checkpoint.created",
        json!({
            "sessionID": "ses_1",
            "checkpointID": "chk_1",
            "trigger": "compaction",
            "state": {"schemaVersion": 1}
        }),
        3_000,
    )
    .await;
    let replaced = store
        .latest_checkpoint("ses_1")
        .await
        .expect("latest replaced")
        .expect("checkpoint");
    assert_eq!(replaced.id, "chk_1");
    assert_eq!(replaced.trigger, "compaction");
    assert_eq!(replaced.created, 3_000);
    assert_eq!(replaced.state, json!({"schemaVersion": 1}));
}

#[tokio::test]
async fn mutation_events_project_and_list_by_repo() {
    let store = Store::open_memory().await.expect("memory store");
    append_event(
        &store,
        "evt_m1",
        "ses_a",
        "mutation.recorded",
        json!({
            "sessionID": "ses_a",
            "tool": "write",
            "action": "fs.write",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:1",
            "files": ["src/a.rs", "src/b.rs"]
        }),
        1_000,
    )
    .await;
    append_event(
        &store,
        "evt_m2",
        "ses_b",
        "mutation.recorded",
        json!({
            "sessionID": "ses_b",
            "actorSessionID": "ses_actor",
            "toolCallID": "call_2",
            "tool": "edit",
            "action": "fs.write",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:2",
            "files": ["src/a.rs"],
            "missionID": "mis_5"
        }),
        2_000,
    )
    .await;
    append_event(
        &store,
        "evt_m3",
        "ses_a",
        "mutation.recorded",
        json!({
            "sessionID": "ses_a",
            "tool": "patch",
            "action": "fs.write",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:3",
            "files": []
        }),
        3_000,
    )
    .await;
    append_event(
        &store,
        "evt_m4",
        "ses_c",
        "mutation.recorded",
        json!({
            "sessionID": "ses_c",
            "tool": "symbol_edit",
            "action": "fs.write",
            "repoRoot": "/repo/b",
            "snapshotHash": "sha:b",
            "files": ["lib.rs"]
        }),
        4_000,
    )
    .await;

    let repo_a = store
        .list_mutations("/repo/a", 0)
        .await
        .expect("repo a mutations");
    assert_eq!(
        repo_a
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_m3", "evt_m2", "evt_m1"]
    );
    let first = repo_a
        .iter()
        .find(|row| row.event_id == "evt_m1")
        .expect("evt_m1");
    assert_eq!(first.mission_id, "ses_a", "session id is the P0 fallback");
    assert_eq!(first.session_id, "ses_a");
    assert_eq!(
        first.actor_session_id, "ses_a",
        "actor falls back to session"
    );
    assert_eq!(first.tool_call_id, "", "missing tool call id is empty");
    assert_eq!(first.tool, "write");
    assert_eq!(first.action, "fs.write");
    assert_eq!(first.repo_root, "/repo/a");
    assert_eq!(first.snapshot_hash, "sha:1");
    assert_eq!(
        first.files,
        vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]
    );
    assert_eq!(first.created, 1_000);

    let second = repo_a
        .iter()
        .find(|row| row.event_id == "evt_m2")
        .expect("evt_m2");
    assert_eq!(second.mission_id, "mis_5");
    assert_eq!(second.actor_session_id, "ses_actor");
    assert_eq!(second.tool_call_id, "call_2");

    let empty = repo_a
        .iter()
        .find(|row| row.event_id == "evt_m3")
        .expect("evt_m3");
    assert!(empty.files.is_empty());

    let limited = store
        .list_mutations("/repo/a", 2)
        .await
        .expect("limited mutations");
    assert_eq!(
        limited
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_m3", "evt_m2"]
    );
    let repo_b = store
        .list_mutations("/repo/b", 0)
        .await
        .expect("repo b mutations");
    assert_eq!(repo_b.len(), 1);
    assert_eq!(repo_b[0].event_id, "evt_m4");
    assert!(
        store
            .list_mutations("/repo/missing", 0)
            .await
            .expect("missing repo")
            .is_empty()
    );
}

#[tokio::test]
async fn event_sequence_stays_dense_and_ephemeral_events_write_nothing() {
    let store = Store::open_memory().await.expect("memory store");
    let seq_verification = append_event(
        &store,
        "evt_seq_1",
        "ses_seq",
        "verification.recorded",
        json!({
            "sessionID": "ses_seq",
            "id": "ver_seq",
            "repoRoot": "/repo",
            "snapshotHash": "sha:1",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "passed"
        }),
        100,
    )
    .await;
    let seq_unknown = append_event(
        &store,
        "evt_seq_2",
        "ses_seq",
        "session.unknown.custom",
        json!({"sessionID": "ses_seq"}),
        200,
    )
    .await;
    let seq_checkpoint = append_event(
        &store,
        "evt_seq_3",
        "ses_seq",
        "checkpoint.created",
        json!({
            "sessionID": "ses_seq",
            "checkpointID": "chk_seq",
            "trigger": "manual",
            "state": {}
        }),
        300,
    )
    .await;
    assert_eq!(
        (seq_verification, seq_unknown, seq_checkpoint),
        (1, 2, 3),
        "new projections must not perturb dense event sequencing"
    );

    let ephemeral = store
        .append_event(NewEvent {
            id: "evt_ephemeral".to_owned(),
            aggregate_id: "ses_seq".to_owned(),
            kind: "session.wait.updated".to_owned(),
            data: json!({"sessionID": "ses_seq"}),
            durable: false,
            version: 1,
            created: 400,
        })
        .await
        .expect("ephemeral append");
    assert_eq!(ephemeral, 0);

    let events = store.events_after("ses_seq", 0, 10).await.expect("events");
    assert_eq!(
        events
            .iter()
            .map(|event| (event.id.as_str(), event.seq, event.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("evt_seq_1", 1, "verification.recorded"),
            ("evt_seq_2", 2, "session.unknown.custom"),
            ("evt_seq_3", 3, "checkpoint.created"),
        ]
    );

    let duplicate = store
        .append_event(NewEvent {
            id: "evt_seq_1".to_owned(),
            aggregate_id: "ses_seq".to_owned(),
            kind: "verification.recorded".to_owned(),
            data: json!({}),
            durable: true,
            version: 1,
            created: 500,
        })
        .await
        .expect_err("duplicate event id");
    assert!(
        matches!(duplicate, StoreError::Conflict(_)),
        "{duplicate:?}"
    );
    let events_after_conflict = store
        .events_after("ses_seq", 0, 10)
        .await
        .expect("events after conflict");
    assert_eq!(events_after_conflict.len(), 3);

    assert_eq!(
        store
            .list_verifications(None, None, None, 0)
            .await
            .expect("verifications")
            .len(),
        1
    );
    assert_eq!(
        store
            .checkpoints_for_session("ses_seq", 0)
            .await
            .expect("checkpoints")
            .len(),
        1
    );
}

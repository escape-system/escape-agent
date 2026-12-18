use escape_store::{NewEvent, Store};
use serde_json::json;
use tempfile::TempDir;

use super::seed_session;
use super::verification_ledger_support::append_event;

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

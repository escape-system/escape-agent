use escape_store::Store;
use serde_json::json;
use tempfile::TempDir;

use super::mission_support::{append_durable, seed_mission};
use super::seed_session;

#[tokio::test]
async fn fresh_database_applies_0020_mission_ledger() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("fresh.sqlite");
    {
        let store = Store::open(&path).await.expect("open fresh store");
        seed_session(&store, "ses_fresh").await;
        seed_mission(&store, "mis_fresh", "ses_fresh", 1_000).await;
    }
    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0020_mission_ledger'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1, "0020 must be journaled on a fresh database");
    for table in [
        "mission",
        "mission_event",
        "mission_plan_node",
        "policy_denied",
        "mission_delivery",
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
        "mission_root_active",
        "mission_parent",
        "mission_event_mission_created",
        "mission_event_kind_created",
        "mission_plan_mission_status",
        "policy_denied_session_created",
        "policy_denied_mission_reason",
        "mission_delivery_mission",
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
    let mission_tables: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master
             WHERE type = 'table' AND name IN
                ('mission', 'mission_event', 'mission_plan_node', 'policy_denied',
                 'mission_delivery')",
            [],
            |row| row.get(0),
        )
        .expect("mission table count");
    assert_eq!(mission_tables, 5);
}

#[tokio::test]
async fn database_at_0019_upgrades_to_0020_preserving_earlier_checksums_and_rows() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("old.sqlite");
    let before_checksums: Vec<(String, String)>;
    {
        let store = Store::open(&path).await.expect("open store");
        seed_session(&store, "ses_pre_upgrade").await;
        append_durable(
            &store,
            "evt_ver_pre",
            "ses_pre_upgrade",
            "verification.recorded",
            json!({
                "sessionID": "ses_pre_upgrade",
                "id": "ver_pre",
                "repoRoot": "/repo/a",
                "snapshotHash": "sha:pre",
                "scope": "root",
                "command": "cargo test",
                "source": "shell",
                "status": "passed"
            }),
            1_000,
        )
        .await;
        let mission = seed_mission(&store, "mis_pre", "ses_pre_upgrade", 1_100).await;
        assert_eq!(mission.id, "mis_pre");
    }

    // Roll the database back to the 0019 shape (no 0020 tables/journal row).
    {
        let connection = rusqlite::Connection::open(&path).expect("raw connection");
        let mut statement = connection
            .prepare(
                "SELECT id, checksum FROM migration
                 WHERE id != '0020_mission_ledger' ORDER BY id",
            )
            .expect("prepare checksum probe");
        before_checksums = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query checksums")
            .collect::<Result<Vec<_>, _>>()
            .expect("checksums");
        assert!(!before_checksums.is_empty());
        connection
            .execute_batch(
                "DROP TABLE IF EXISTS mission_delivery;
                 DROP TABLE IF EXISTS policy_denied;
                 DROP TABLE IF EXISTS mission_plan_node;
                 DROP TABLE IF EXISTS mission_event;
                 DROP TABLE IF EXISTS mission;
                 DELETE FROM migration WHERE id = '0020_mission_ledger';",
            )
            .expect("roll back 0020");
        let present: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'mission'",
                [],
                |row| row.get(0),
            )
            .expect("table probe");
        assert_eq!(present, 0, "simulated old database must lack 0020 tables");
    }

    let store = Store::open(&path).await.expect("reopen migrates");
    let verifications = store
        .list_verifications(Some("/repo/a"), None, None, 0)
        .await
        .expect("0019 rows preserved");
    assert_eq!(verifications.len(), 1);
    assert_eq!(verifications[0].id, "ver_pre");
    let created = seed_mission(&store, "mis_post", "ses_pre_upgrade", 2_000).await;
    assert_eq!(created.id, "mis_post");
    let events = store
        .mission_events("mis_post", 0, 0)
        .await
        .expect("events after upgrade");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].seq, 1);
    drop(store);

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0020_mission_ledger'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1, "0020 must be journaled after upgrade");
    let mut statement = connection
        .prepare(
            "SELECT id, checksum FROM migration
             WHERE id != '0020_mission_ledger' ORDER BY id",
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

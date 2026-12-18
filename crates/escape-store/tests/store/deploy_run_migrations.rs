use escape_store::Store;
use serde_json::json;
use tempfile::TempDir;

use super::seed_session;

#[tokio::test]
async fn fresh_database_applies_0021_deploy_audit() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("fresh.sqlite");
    {
        let store = Store::open(&path).await.expect("open fresh store");
        seed_session(&store, "ses_fresh").await;
    }
    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0021_deploy_audit'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1, "0021 must be journaled on a fresh database");

    let table: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'deploy_run'",
            [],
            |row| row.get(0),
        )
        .expect("table probe");
    assert_eq!(table, 1, "deploy_run must exist");

    let mut columns = Vec::new();
    {
        let mut statement = connection
            .prepare("PRAGMA table_info(deploy_run)")
            .expect("table info");
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .expect("columns");
        for row in rows {
            columns.push(row.expect("column row"));
        }
    }
    let names: Vec<&str> = columns.iter().map(|(name, ..)| name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "id",
            "service_id",
            "repo_id",
            "artifact_path",
            "target_path",
            "artifact_digest",
            "previous_target_path",
            "rollback_path",
            "phase",
            "error",
            "created",
            "updated",
        ]
    );
    let not_null: Vec<&str> = columns
        .iter()
        .filter(|(.., notnull, _, _)| *notnull == 1)
        .map(|(name, ..)| name.as_str())
        .collect();
    assert_eq!(
        not_null,
        vec![
            "service_id",
            "repo_id",
            "artifact_path",
            "target_path",
            "artifact_digest",
            "phase",
            "created",
            "updated",
        ],
        "deploy_run NOT NULL columns match the frozen DDL (id is the primary key)"
    );
    assert_eq!(
        columns.iter().find(|(name, ..)| name == "id").unwrap().4,
        1,
        "id is the primary key"
    );

    for index in [
        "deploy_run_service_created",
        "deploy_run_phase",
        "job_audit_lane_queued",
        "event_session_kind_created",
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

    // Audit index columns use the real shipped columns:
    // job(lane, queued) and event(aggregate_id, type, created).
    let job_index: Vec<String> = index_columns(&connection, "job_audit_lane_queued");
    assert_eq!(job_index, vec!["lane", "queued"]);
    let event_index: Vec<String> = index_columns(&connection, "event_session_kind_created");
    assert_eq!(event_index, vec!["aggregate_id", "type", "created"]);
}

#[tokio::test]
async fn database_at_0020_upgrades_to_0021_preserving_audit_checksums_and_rows() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("upgrade.sqlite");
    let before_checksums: Vec<(String, String)>;
    {
        let store = Store::open(&path).await.expect("open store");
        seed_session(&store, "ses_pre_upgrade").await;
        store
            .save_job(&json!({
                "id": "job_pre_upgrade",
                "kind": "command",
                "lane": "default",
                "queuedMs": 1_000,
                "state": { "state": "succeeded" },
                "notifySessionId": "ses_pre_upgrade"
            }))
            .await
            .expect("seed job row");
        store
            .save_deploy_run(escape_store::DeployRunRow {
                id: "job_pre_deploy".to_owned(),
                service_id: "api".to_owned(),
                repo_id: "escape".to_owned(),
                artifact_path: "/work/artifact".to_owned(),
                target_path: "/work/live/api".to_owned(),
                artifact_digest: "sha256:pre".to_owned(),
                previous_target_path: None,
                rollback_path: None,
                phase: escape_types::DeployPhase::Staged,
                error: None,
                created: 1_100,
                updated: 1_100,
            })
            .await
            .expect("seed deploy row");
    }

    // Roll the database back to the 0020 shape (no 0021 table/indexes/row).
    {
        let connection = rusqlite::Connection::open(&path).expect("raw connection");
        let mut statement = connection
            .prepare(
                "SELECT id, checksum FROM migration
                 WHERE id != '0021_deploy_audit' ORDER BY id",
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
                "DROP TABLE IF EXISTS deploy_run;
                 DROP INDEX IF EXISTS deploy_run_service_created;
                 DROP INDEX IF EXISTS deploy_run_phase;
                 DROP INDEX IF EXISTS job_audit_lane_queued;
                 DROP INDEX IF EXISTS event_session_kind_created;
                 DELETE FROM migration WHERE id = '0021_deploy_audit';",
            )
            .expect("roll back 0021");
        let present: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE type = 'table' AND name = 'deploy_run'",
                [],
                |row| row.get(0),
            )
            .expect("table probe");
        assert_eq!(present, 0, "simulated old database must lack deploy_run");
    }

    let store = Store::open(&path).await.expect("reopen migrates");
    let jobs = store.jobs(0).await.expect("jobs preserved");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "job_pre_upgrade");
    assert!(
        store
            .get_deploy_run("job_pre_deploy")
            .await
            .expect("probe after rollback")
            .is_none(),
        "simulated 0020 rollback removed the 0021 table"
    );
    let upgraded_row = escape_store::DeployRunRow {
        id: "job_post_deploy".to_owned(),
        service_id: "api".to_owned(),
        repo_id: "escape".to_owned(),
        artifact_path: "/work/artifact".to_owned(),
        target_path: "/work/live/api".to_owned(),
        artifact_digest: String::new(),
        previous_target_path: None,
        rollback_path: None,
        phase: escape_types::DeployPhase::Pending,
        error: None,
        created: 2_000,
        updated: 2_000,
    };
    store
        .save_deploy_run(upgraded_row.clone())
        .await
        .expect("write after upgrade");
    assert_eq!(
        store.get_deploy_run("job_post_deploy").await.expect("get"),
        Some(upgraded_row)
    );
    drop(store);

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0021_deploy_audit'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1, "0021 must be journaled after upgrade");
    let after_checksums = checksums_without_0021(&connection);
    assert_eq!(
        after_checksums, before_checksums,
        "upgrading must not alter earlier migration checksums"
    );

    // Reopening again is a no-op (0021 stays journaled, rows intact).
    drop(connection);
    let reopened = Store::open(&path).await.expect("reopen idempotent");
    assert_eq!(
        reopened
            .get_deploy_run("job_post_deploy")
            .await
            .expect("get")
            .map(|row| row.id),
        Some("job_post_deploy".to_owned())
    );
    assert_eq!(reopened.jobs(0).await.expect("jobs").len(), 1);
    drop(reopened);
    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    assert_eq!(checksums_without_0021(&connection), before_checksums);
}

fn checksums_without_0021(connection: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare(
            "SELECT id, checksum FROM migration
             WHERE id != '0021_deploy_audit' ORDER BY id",
        )
        .expect("prepare checksum probe");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query checksums")
        .collect::<Result<Vec<_>, _>>()
        .expect("checksums")
}

fn index_columns(connection: &rusqlite::Connection, index: &str) -> Vec<String> {
    let sql = format!("PRAGMA index_info({index})");
    let mut statement = connection.prepare(&sql).expect("prepare index info");
    let mut columns = statement
        .query_map([], |row| row.get::<_, String>(2))
        .expect("index columns")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect columns");
    columns.retain(|name| !name.is_empty());
    columns
}

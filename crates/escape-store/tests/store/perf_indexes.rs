use escape_store::{NewEvent, NewMessage, SlimOptions, Store};
use serde_json::json;
use tempfile::TempDir;

use super::seed_session;

#[tokio::test]
async fn fresh_and_upgraded_0025_store_perf_indexes_and_fts_map() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("perf.sqlite");
    let before_checksums: Vec<(String, String)>;
    {
        let store = Store::open(&path).await.expect("open fresh store");
        let session = seed_session(&store, "ses_perf_fts").await;
        store
            .append_message(NewMessage {
                id: "msg_pre_0025".to_owned(),
                session_id: session.clone(),
                kind: "user".to_owned(),
                data: json!({ "text": "legacyftstoken" }),
                time_created: 1_000,
            })
            .await
            .expect("seed message");
        store
            .append_message(NewMessage {
                id: "msg_keep_0025".to_owned(),
                session_id: session.clone(),
                kind: "user".to_owned(),
                data: json!({ "text": "keepftstoken" }),
                time_created: 1_100,
            })
            .await
            .expect("seed kept message");
    }

    // Verify 0025 artifacts exist on a fresh database, then simulate a pre-0025
    // database whose `session_message_fts` already has populated rows.
    {
        let connection = rusqlite::Connection::open(&path).expect("raw connection");
        for (kind, name) in [
            ("table", "session_message_fts_map"),
            ("index", "verification_created_id_idx"),
            ("index", "job_state_queued_idx"),
        ] {
            let count: i64 = connection
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = ?1 AND name = ?2",
                    [kind, name],
                    |row| row.get(0),
                )
                .expect("schema probe");
            assert_eq!(count, 1, "{kind} {name} must exist");
        }
        before_checksums = {
            let mut stmt = connection
                .prepare(
                    "SELECT id, checksum FROM migration
                     WHERE id != '0025_store_perf_indexes' ORDER BY id",
                )
                .expect("checksum query");
            let result = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("rows")
                .collect::<Result<Vec<_>, _>>()
                .expect("checksums");
            drop(stmt);
            result
        };
        connection
            .execute_batch(
                "DROP TABLE IF EXISTS session_message_fts_map;
                 DROP INDEX IF EXISTS verification_created_id_idx;
                 DROP INDEX IF EXISTS job_state_queued_idx;
                 DELETE FROM migration WHERE id = '0025_store_perf_indexes';",
            )
            .expect("roll back 0025");
    }

    let store = Store::open(&path).await.expect("reopen migrates 0025");

    // Updating a pre-0025 message replaces its mapped FTS row without leaving
    // the old token behind.
    store
        .update_message(
            "ses_perf_fts",
            "msg_pre_0025",
            json!({ "text": "updatedftstoken" }),
        )
        .await
        .expect("update pre-0025 message");
    assert!(
        store
            .search_messages_fts("legacyftstoken", 10)
            .await
            .expect("old token search")
            .is_empty()
    );
    let hits = store
        .search_messages_fts("updatedftstoken", 10)
        .await
        .expect("new token search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, "msg_pre_0025");

    // Clearing text removes both FTS and map rows.
    store
        .update_message("ses_perf_fts", "msg_pre_0025", json!({}))
        .await
        .expect("clear message");
    assert!(
        store
            .search_messages_fts("updatedftstoken", 10)
            .await
            .expect("cleared search")
            .is_empty()
    );

    // Truncating removes FTS entries via the rowid map cleanly.
    let seq = store
        .message_seq("ses_perf_fts", "msg_keep_0025")
        .await
        .expect("seq")
        .expect("present");
    store
        .truncate_session("ses_perf_fts", seq)
        .await
        .expect("truncate");
    assert!(
        store
            .search_messages_fts("keepftstoken", 10)
            .await
            .expect("truncated search")
            .is_empty()
    );

    // Reindexing rebuilds both FTS and map cleanly.
    store
        .append_message(NewMessage {
            id: "msg_reindexed".to_owned(),
            session_id: "ses_perf_fts".to_owned(),
            kind: "user".to_owned(),
            data: json!({ "text": "reindexedftstoken" }),
            time_created: 2_000,
        })
        .await
        .expect("append");
    let report = store.reindex_message_fts().await.expect("reindex");
    assert_eq!(report.indexed, 1);
    let hits = store
        .search_messages_fts("reindexedftstoken", 10)
        .await
        .expect("reindexed search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, "msg_reindexed");
    drop(store);

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let mut stmt = connection
        .prepare(
            "SELECT id, checksum FROM migration
             WHERE id != '0025_store_perf_indexes' ORDER BY id",
        )
        .expect("checksum query");
    let after_checksums: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("checksums");
    assert_eq!(after_checksums, before_checksums);
}

#[tokio::test]
async fn events_in_open_window_uses_index_and_avoids_like_wildcards() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("events.sqlite");
    let store = Store::open(&path).await.expect("open store");
    let session = seed_session(&store, "ses_open_win").await;

    for (id, kind, created) in [
        ("evt_before", "verify_run", 10),
        ("evt_done", "session.idle", 20),
        ("evt_match", "verify_run", 30),
        ("evt_lookalike", "verifyXrun", 40),
    ] {
        store
            .append_event(NewEvent {
                id: id.to_owned(),
                aggregate_id: session.clone(),
                kind: kind.to_owned(),
                data: json!({ "sessionID": session }),
                durable: true,
                version: 1,
                created,
            })
            .await
            .expect("append event");
    }

    let open = store
        .events_in_open_window(&session, &["session.idle"], "verify_run")
        .await
        .expect("open window");
    let open_ids: Vec<&str> = open.iter().map(|ev| ev.id.as_str()).collect();
    assert_eq!(open_ids, vec!["evt_match"]);
    drop(store);

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let details: Vec<String> = {
        let mut stmt = connection
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT id, aggregate_id, seq, created, type, data
                 FROM event
                 WHERE aggregate_id = ?1 AND type >= ?2 AND type < ?3 AND seq > ?4
                 ORDER BY seq ASC",
            )
            .expect("explain");
        let rows = stmt
            .query_map(["ses_open_win", "verify_run.", "verify_run/", "0"], |row| {
                row.get::<_, String>(3)
            })
            .expect("plan rows");
        rows.collect::<Result<Vec<_>, _>>().expect("collect plan")
    };
    assert!(
        details
            .iter()
            .any(|line| line.contains("event_aggregate_type_seq")
                || line.contains("sqlite_autoindex_event_2")),
        "expected indexed SEARCH (not full scan), got {details:?}"
    );
    assert!(
        details.iter().all(|line| !line.starts_with("SCAN ")),
        "expected no table scan, got {details:?}"
    );
}

#[tokio::test]
async fn slim_redundant_events_dry_run_reads_without_modifying_rows() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_slim_read").await;
    store
        .mark_session_idle(&session, 2, "completed")
        .await
        .expect("idle");
    let big = "x".repeat(6_000);
    store
        .append_event(NewEvent {
            id: "evt_reason_dry".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.reasoning.ended".to_owned(),
            data: json!({
                "sessionID": session,
                "assistantMessageID": "msg_1",
                "ordinal": 0,
                "text": big
            }),
            durable: true,
            version: 1,
            created: 3,
        })
        .await
        .expect("event");

    let report = store
        .slim_redundant_events(SlimOptions {
            min_bytes: 512,
            apply: false,
            only_idle: true,
        })
        .await
        .expect("dry run");
    assert!(!report.applied);
    assert_eq!(report.candidates, 1);
    assert_eq!(report.slimmed, 0);
    let events = store.events_after(&session, 0, 10).await.expect("events");
    assert_eq!(events[0].data["text"], big);
}

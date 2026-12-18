use escape_store::{NewEvent, SessionQuery, Store, StoreError};
use serde_json::json;
use tempfile::TempDir;

use super::{ids, new_session, seed_session};

#[tokio::test]
async fn event_projection_rebuilds_rows() {
    let store = Store::open_memory().await.expect("memory store");
    let session = "ses_projected";

    store
        .append_event(NewEvent {
            id: "evt_created".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.created".to_owned(),
            data: json!({
                "sessionID": session,
                "projectID": "prj_projected",
                "location": { "directory": "/tmp/projected" },
                "subpath": "src",
                "title": "projected",
                "agent": "build",
                "metadata": { "source": "event" },
                "permissions": [],
            }),
            durable: true,
            version: 1,
            created: 5_000,
        })
        .await
        .expect("created event");
    let created = store
        .get_session(session)
        .await
        .expect("get")
        .expect("session projected from event");
    assert_eq!(created["title"], "projected");
    assert_eq!(created["agent"], "build");
    assert_eq!(created["location"]["directory"], "/tmp/projected");
    assert_eq!(created["subpath"], "src");

    store
        .append_event(NewEvent {
            id: "evt_enqueued".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.inbox.enqueued".to_owned(),
            data: json!({
                "sessionID": session,
                "inboxID": "msg_projected",
                "item": {
                    "type": "user",
                    "payload": { "text": "promote me" },
                    "delivery": "steer",
                },
            }),
            durable: true,
            version: 1,
            created: 5_100,
        })
        .await
        .expect("enqueued event");
    let pending = store.list_inbox(session).await.expect("inbox");
    assert_eq!(ids(&pending), vec!["msg_projected"]);

    store
        .append_event(NewEvent {
            id: "evt_delivered".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.inbox.delivered".to_owned(),
            data: json!({ "sessionID": session, "inboxID": "msg_projected" }),
            durable: true,
            version: 1,
            created: 5_200,
        })
        .await
        .expect("delivered event");
    assert!(store.list_inbox(session).await.expect("inbox").is_empty());
    let message = store
        .get_message(session, "msg_projected")
        .await
        .expect("get")
        .expect("message projected");
    assert_eq!(message["type"], "user");
    assert_eq!(message["text"], "promote me");
    assert_eq!(message["time"]["created"], 5_200);

    store
        .append_event(NewEvent {
            id: "evt_renamed".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.renamed".to_owned(),
            data: json!({ "sessionID": session, "title": "renamed" }),
            durable: true,
            version: 1,
            created: 5_300,
        })
        .await
        .expect("renamed event");
    let renamed = store
        .get_session(session)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(renamed["title"], "renamed");

    store
        .append_event(NewEvent {
            id: "evt_synthetic".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.synthetic".to_owned(),
            data: json!({ "sessionID": session, "text": "notice", "description": "note" }),
            durable: true,
            version: 1,
            created: 5_400,
        })
        .await
        .expect("synthetic event");
    let synthetic = store
        .get_message(session, "msg_synthetic")
        .await
        .expect("get")
        .expect("synthetic message projected");
    assert_eq!(synthetic["type"], "synthetic");
    assert_eq!(synthetic["text"], "notice");

    store
        .append_event(NewEvent {
            id: "evt_archived".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.archived".to_owned(),
            data: json!({ "sessionID": session }),
            durable: true,
            version: 1,
            created: 5_500,
        })
        .await
        .expect("archived event");
    let archived = store
        .list_sessions(SessionQuery {
            archived: Some(true),
            ..Default::default()
        })
        .await
        .expect("archived sessions");
    assert_eq!(ids(&archived.items), vec![session]);

    store
        .append_event(NewEvent {
            id: "evt_deleted".to_owned(),
            aggregate_id: session.to_owned(),
            kind: "session.deleted".to_owned(),
            data: json!({ "sessionID": session }),
            durable: true,
            version: 2,
            created: 5_600,
        })
        .await
        .expect("deleted event");
    assert!(store.get_session(session).await.expect("get").is_none());
    let events = store.events_after(session, 0, 100).await.expect("events");
    assert_eq!(
        events.len(),
        7,
        "the log survives the session.deleted event"
    );
    assert_eq!(events[6].kind, "session.deleted");
    assert_eq!(events[6].version, 2);
}

#[tokio::test]
async fn a_database_is_owned_by_one_server_at_a_time() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("owned.sqlite");
    let store = Store::open(&path).await.expect("first open");
    let error = Store::open(&path).await.expect_err("second open must fail");
    match error {
        StoreError::Conflict(message) => {
            assert!(
                message.contains("already in use"),
                "unexpected conflict message: {message}"
            );
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    drop(store);
    let reopened = Store::open(&path).await.expect("reopen after drop");
    drop(reopened);
}

#[tokio::test]
async fn active_child_count_propagates_a_sql_failure() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("count.sqlite");
    let store = Store::open(&path).await.expect("open store");
    store
        .create_session(new_session("ses_parent", "prj_1", "/tmp/one", 1_000))
        .await
        .expect("parent");
    assert_eq!(
        store.active_child_count("ses_parent").await.expect("count"),
        0,
        "a session without children counts zero"
    );

    // A second connection to the same file drops the table the count reads.
    // The store's read pool then hits a real `no such table` from SQLite.
    {
        let attacker = rusqlite::Connection::open(&path).expect("second connection");
        attacker
            .execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE session_v2;")
            .expect("drop the table the count reads");
    }

    let error = store
        .active_child_count("ses_parent")
        .await
        .expect_err("a missing table must not read as zero children");
    assert!(
        matches!(error, StoreError::Sqlite(_)),
        "expected a propagated sqlite error, got {error:?}"
    );
}

#[tokio::test]
async fn session_transitions_report_a_missing_session() {
    let store = Store::open_memory().await.expect("memory store");
    let absent = "ses_absent";

    // Each of these writes is immediately followed by a durable publish, so a
    // silent `Ok(())` would announce state that no row carries.
    let error = store
        .mark_session_busy(absent, 2_000)
        .await
        .expect_err("busy on a missing session");
    assert!(matches!(error, StoreError::NotFound(_)), "{error:?}");

    let error = store
        .mark_session_idle(absent, 2_000, "succeeded")
        .await
        .expect_err("idle on a missing session");
    assert!(matches!(error, StoreError::NotFound(_)), "{error:?}");

    let error = store
        .mark_session_idle_with_reason(absent, 2_000, "interrupted", Some("user"))
        .await
        .expect_err("idle with reason on a missing session");
    assert!(matches!(error, StoreError::NotFound(_)), "{error:?}");

    let error = store
        .add_session_usage(absent, 0.5, 1, 2, 3, 4, 5)
        .await
        .expect_err("usage on a missing session");
    assert!(matches!(error, StoreError::NotFound(_)), "{error:?}");

    // The guard must not reject a row that exists.
    let session = seed_session(&store, "ses_live").await;
    store
        .mark_session_busy(&session, 2_000)
        .await
        .expect("busy on a live session");
    store
        .mark_session_idle(&session, 3_000, "succeeded")
        .await
        .expect("idle on a live session");
    store
        .add_session_usage(&session, 0.5, 1, 2, 3, 4, 5)
        .await
        .expect("usage on a live session");
    // Non-finite cost must be sanitized to 0.0 instead of poisoning SQLite cost to NULL.
    store
        .add_session_usage(&session, f64::NAN, 1, 0, 0, 0, 0)
        .await
        .expect("non-finite cost is sanitized");
    let info = store
        .get_session(&session)
        .await
        .expect("get")
        .expect("live session");
    assert_eq!(info["outcome"], "succeeded");
    assert_eq!(info["cost"], 0.5);
    assert_eq!(info["tokens"]["input"], 2);
    assert_eq!(info["tokens"]["cache"]["read"], 4);
}

#[tokio::test]
async fn projected_session_without_directory_falls_back_to_the_project_root() {
    let store = Store::open_memory().await.expect("memory store");
    // The project row carries the real directory; the projected session row
    // below has no `location` and therefore a NULL `directory` column.
    store
        .create_session(new_session(
            "ses_seed",
            "prj_fallback",
            "/tmp/fallback",
            1_000,
        ))
        .await
        .expect("seed session");
    store
        .append_event(NewEvent {
            id: "evt_created_no_dir".to_owned(),
            aggregate_id: "ses_no_dir".to_owned(),
            kind: "session.created".to_owned(),
            data: json!({
                "sessionID": "ses_no_dir",
                "projectID": "prj_fallback",
                "title": "no dir",
            }),
            durable: true,
            version: 1,
            created: 2_000,
        })
        .await
        .expect("created event");

    // `Session.Info.location` is a required property, so every read path must
    // fill it even when the session row has no directory of its own.
    let info = store
        .get_session("ses_no_dir")
        .await
        .expect("get")
        .expect("projected session");
    assert_eq!(info["location"]["directory"], "/tmp/fallback");

    let listed = store
        .list_sessions(SessionQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("list");
    let row = listed
        .items
        .iter()
        .find(|item| item["id"] == "ses_no_dir")
        .expect("projected session listed");
    assert_eq!(row["location"]["directory"], "/tmp/fallback");
}

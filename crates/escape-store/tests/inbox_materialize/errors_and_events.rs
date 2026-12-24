use escape_store::{Delivery, NewInbox, NewMessage, Store, StoreError};
use serde_json::json;

use super::{messages, peer_inbox, seed_session};

#[tokio::test]
async fn enqueue_materialized_rolls_back_both_rows_on_a_message_id_collision() {
    let store = Store::open_memory().await.expect("memory store");
    let owner = seed_session(&store, "ses_materialize_owner").await;
    let target = seed_session(&store, "ses_materialize_target").await;

    // `session_message.id` is a database-wide primary key while the inbox
    // duplicate check only looks at `session_inbox`, so the message insert can
    // fail after the inbox insert succeeded. The transaction must then leave no
    // executable inbox row and no partial message behind.
    store
        .append_message(NewMessage {
            id: "msg_materialize_collision".to_owned(),
            session_id: owner.clone(),
            kind: "user".to_owned(),
            data: json!({ "text": "seed" }),
            time_created: 1_000,
        })
        .await
        .expect("seed owner message");

    let error = store
        .enqueue_materialized(&peer_inbox(
            &target,
            "msg_materialize_collision",
            Delivery::Queue,
        ))
        .await
        .expect_err("cross-session id collision must fail");
    assert!(
        matches!(error, StoreError::Conflict(_)),
        "collision maps to Conflict, got {error:?}"
    );

    assert!(
        store
            .list_inbox(&target)
            .await
            .expect("target inbox")
            .is_empty(),
        "failed admission left an executable inbox row"
    );
    assert!(
        store
            .get_message(&target, "msg_materialize_collision")
            .await
            .expect("target message")
            .is_none()
    );
    assert_eq!(
        store
            .get_message(&owner, "msg_materialize_collision")
            .await
            .expect("owner message")
            .expect("owner row")["text"],
        "seed"
    );
}

#[tokio::test]
async fn enqueue_materialized_rejects_control_kinds_and_bad_payloads() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_materialize_reject").await;

    for kind in ["compaction", "move"] {
        let error = store
            .enqueue_materialized(&NewInbox {
                id: format!("msg_{kind}_reject"),
                session_id: session.clone(),
                kind: kind.to_owned(),
                payload: json!({}),
                delivery: Delivery::Queue,
            })
            .await
            .expect_err("control kinds have no transcript message");
        assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    }

    let error = store
        .enqueue_materialized(&NewInbox {
            id: "msg_bad_payload".to_owned(),
            session_id: session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!("not an object"),
            delivery: Delivery::Queue,
        })
        .await
        .expect_err("payload must be an object");
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");

    let error = store
        .enqueue_materialized(&NewInbox {
            id: "msg_bad_metadata".to_owned(),
            session_id: session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({ "text": "x", "metadata": "not an object" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect_err("metadata must be an object");
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");

    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());
    assert!(messages(&store, &session).await.is_empty());
}

#[tokio::test]
async fn delivered_event_relay_flips_the_materialized_row_without_duplicating() {
    use escape_store::NewEvent;

    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_delivered_event").await;

    store
        .enqueue_materialized(&peer_inbox(
            &session,
            "msg_event_delivered",
            Delivery::Steer,
        ))
        .await
        .expect("enqueue materialized");

    // Replaying the durable delivery (the server/runtime publishes it after a
    // promote) must update the existing row in place.
    store
        .append_event(NewEvent {
            id: "evt_inbox_delivered".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.inbox.delivered".to_owned(),
            data: json!({ "sessionID": session, "inboxID": "msg_event_delivered" }),
            durable: true,
            version: 1,
            created: 9_000,
        })
        .await
        .expect("delivered event");

    let listed = messages(&store, &session).await;
    assert_eq!(listed.len(), 1, "delivery replayed a duplicate: {listed:?}");
    assert_eq!(listed[0]["id"], "msg_event_delivered");
    assert_eq!(listed[0]["metadata"]["delivered"], true);
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());
}

#[tokio::test]
async fn cancelled_event_relay_marks_peer_without_duplicating() {
    use escape_store::NewEvent;

    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_cancelled_event").await;

    store
        .enqueue_materialized(&peer_inbox(
            &session,
            "msg_event_cancelled",
            Delivery::Queue,
        ))
        .await
        .expect("enqueue materialized");

    store
        .append_event(NewEvent {
            id: "evt_inbox_cancelled".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.inbox.cancelled".to_owned(),
            data: json!({ "sessionID": session, "inboxID": "msg_event_cancelled" }),
            durable: true,
            version: 1,
            created: 9_100,
        })
        .await
        .expect("cancelled event");

    let listed = messages(&store, &session).await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["metadata"]["cancelled"], true);
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());
}

#[tokio::test]
async fn consume_inbox_retires_a_doorbell_without_marking_it_cancelled() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_consume").await;

    store
        .enqueue_materialized(&peer_inbox(&session, "msg_consumed", Delivery::Steer))
        .await
        .expect("enqueue materialized");
    assert!(
        store
            .consume_inbox(&session, "msg_consumed")
            .await
            .expect("consume")
    );
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());

    let message = store
        .get_message(&session, "msg_consumed")
        .await
        .expect("get")
        .expect("message kept");
    assert!(
        message["metadata"].get("cancelled").is_none(),
        "delivery must not look cancelled: {message}"
    );
    assert_eq!(message["metadata"]["delivered"], false);
}

#[tokio::test]
async fn cancel_inbox_and_event_relay_mark_non_peer_materialized_rows() {
    use escape_store::NewEvent;

    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_cancel_non_peer").await;

    for id in ["msg_non_peer_cancel", "msg_non_peer_evt"] {
        store
            .enqueue_materialized(&NewInbox {
                id: id.to_owned(),
                session_id: session.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({ "text": format!("materialized {id}") }),
                delivery: Delivery::Queue,
            })
            .await
            .expect("enqueue materialized");
    }

    assert!(
        store
            .cancel_inbox(&session, "msg_non_peer_cancel")
            .await
            .expect("cancel")
    );
    let direct = store
        .get_message(&session, "msg_non_peer_cancel")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(direct["metadata"]["cancelled"], true);
    assert!(direct["metadata"]["cancelledAt"].as_i64().unwrap() > 0);
    assert!(direct["metadata"].get("source").is_none());

    store
        .append_event(NewEvent {
            id: "evt_non_peer_cancel".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.inbox.cancelled".to_owned(),
            data: json!({ "sessionID": session, "inboxID": "msg_non_peer_evt" }),
            durable: true,
            version: 1,
            created: 9_200,
        })
        .await
        .expect("cancelled event");
    let relayed = store
        .get_message(&session, "msg_non_peer_evt")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(relayed["metadata"]["cancelled"], true);
    assert_eq!(relayed["metadata"]["delivered"], false);

    // Replaying delivery on a pre-cancelled materialised row must preserve cancelled.
    store
        .enqueue_materialized(&NewInbox {
            id: "msg_evt_precancel".to_owned(),
            session_id: session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({ "text": "do not deliver", "metadata": { "cancelled": true } }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue pre-cancelled");
    store
        .append_event(NewEvent {
            id: "evt_precancel_deliver".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.inbox.delivered".to_owned(),
            data: json!({ "sessionID": session, "inboxID": "msg_evt_precancel" }),
            durable: true,
            version: 1,
            created: 9_300,
        })
        .await
        .expect("delivered event");
    let precancel = store
        .get_message(&session, "msg_evt_precancel")
        .await
        .expect("get")
        .expect("kept");
    assert_eq!(precancel["metadata"]["cancelled"], true);
    assert_eq!(precancel["metadata"]["delivered"], false);
}

#[tokio::test]
async fn enqueue_materialized_indexes_fts_on_admit_and_promote() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_materialize_fts").await;

    store
        .enqueue_materialized(&NewInbox {
            id: "msg_mat_fts".to_owned(),
            session_id: session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({ "text": "cobaltmaterializedtoken" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue materialized");
    let hits = store
        .search_messages_fts("cobaltmaterializedtoken", 10)
        .await
        .expect("fts admit");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, "msg_mat_fts");

    store
        .promote_inbox(&session, "msg_mat_fts")
        .await
        .expect("promote")
        .expect("delivered");
    let hits_after = store
        .search_messages_fts("cobaltmaterializedtoken", 10)
        .await
        .expect("fts promote");
    assert_eq!(hits_after.len(), 1);
    assert_eq!(hits_after[0].message_id, "msg_mat_fts");
}

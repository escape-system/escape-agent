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
        matches!(error, StoreError::Sqlite(_)),
        "collision surfaces the primary-key failure, got {error:?}"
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

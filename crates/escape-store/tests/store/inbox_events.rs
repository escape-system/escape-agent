use escape_store::{Delivery, MessageQuery, NewEvent, NewInbox, Store, StoreError};
use serde_json::json;

use super::{child_session, ids, new_message, new_session, seed_session};

#[tokio::test]
async fn inbox_enqueue_promote_cancel_and_delivery() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_inbox").await;

    let queued = store
        .enqueue(NewInbox {
            id: "msg_inbox_user".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "hello" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue user");
    assert_eq!(queued["delivery"], "queue");
    assert_eq!(queued["payload"]["text"], "hello");
    assert_eq!(queued["type"], "user");

    store
        .enqueue(NewInbox {
            id: "msg_inbox_synthetic".to_owned(),
            session_id: session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({ "text": "notice" }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue synthetic");

    let duplicate = store
        .enqueue(NewInbox {
            id: "msg_inbox_user".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "again" }),
            delivery: Delivery::Queue,
        })
        .await;
    assert!(matches!(duplicate, Err(StoreError::Conflict(_))));

    let pending = store.list_inbox(&session).await.expect("list inbox");
    assert_eq!(ids(&pending), vec!["msg_inbox_user", "msg_inbox_synthetic"]);

    store
        .set_delivery(&session, "msg_inbox_user", Delivery::Steer)
        .await
        .expect("set delivery");
    let pending = store.list_inbox(&session).await.expect("list inbox");
    assert_eq!(pending[0]["delivery"], "steer");

    let promoted = store
        .promote_inbox(&session, "msg_inbox_user")
        .await
        .expect("promote")
        .expect("promoted message");
    assert_eq!(promoted["id"], "msg_inbox_user");
    assert_eq!(promoted["type"], "user");
    assert_eq!(promoted["text"], "hello");
    assert_eq!(promoted["sessionID"], session);
    assert!(
        store
            .get_message(&session, "msg_inbox_user")
            .await
            .expect("get message")
            .is_some()
    );

    let pending = store.list_inbox(&session).await.expect("list inbox");
    assert_eq!(ids(&pending), vec!["msg_inbox_synthetic"]);
    assert!(
        store
            .promote_inbox(&session, "msg_inbox_synthetic")
            .await
            .expect("promote")
            .is_some()
    );
    assert!(store.list_inbox(&session).await.expect("list").is_empty());
    assert!(
        store
            .promote_inbox(&session, "msg_inbox_user")
            .await
            .expect("promote again")
            .is_none()
    );

    assert!(
        !store
            .cancel_inbox(&session, "msg_inbox_user")
            .await
            .expect("cancel absent")
    );

    store
        .enqueue(NewInbox {
            id: "msg_inbox_move".to_owned(),
            session_id: session.clone(),
            kind: "move".to_owned(),
            payload: json!({ "location": { "directory": "/tmp/two" } }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue move");
    assert!(
        store
            .promote_inbox(&session, "msg_inbox_move")
            .await
            .expect("promote control")
            .is_none()
    );
    assert_eq!(store.list_inbox(&session).await.expect("list").len(), 1);
    assert!(
        store
            .cancel_inbox(&session, "msg_inbox_move")
            .await
            .expect("cancel move")
    );

    let unknown = store
        .set_delivery(&session, "msg_inbox_missing", Delivery::Queue)
        .await;
    assert!(matches!(unknown, Err(StoreError::NotFound(_))));

    let bad_kind = store
        .enqueue(NewInbox {
            id: "msg_inbox_bad".to_owned(),
            session_id: session.clone(),
            kind: "bogus".to_owned(),
            payload: json!({ "text": "x" }),
            delivery: Delivery::Queue,
        })
        .await;
    assert!(matches!(bad_kind, Err(StoreError::Invalid(_))));
}

#[tokio::test]
async fn sequence_is_monotonic_and_dense() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_seq").await;

    let first = store
        .append_event(NewEvent {
            id: "evt_1".to_owned(),
            aggregate_id: session.clone(),
            kind: "test.ping".to_owned(),
            data: json!({ "n": 1 }),
            durable: true,
            version: 1,
            created: 10,
        })
        .await
        .expect("event one");
    let second = store
        .append_event(NewEvent {
            id: "evt_2".to_owned(),
            aggregate_id: session.clone(),
            kind: "test.ping".to_owned(),
            data: json!({ "n": 2 }),
            durable: true,
            version: 2,
            created: 11,
        })
        .await
        .expect("event two");
    assert_eq!(first, 1);
    assert_eq!(second, 2);

    store
        .append_message(new_message(
            &session,
            "msg_seq",
            "user",
            "consumes a seq",
            12,
        ))
        .await
        .expect("message");
    let third = store
        .append_event(NewEvent {
            id: "evt_3".to_owned(),
            aggregate_id: session.clone(),
            kind: "test.ping".to_owned(),
            data: json!({ "n": 3 }),
            durable: true,
            version: 1,
            created: 13,
        })
        .await
        .expect("event three");
    assert_eq!(third, second + 2, "message reserved a sequence number");

    let ephemeral = store
        .append_event(NewEvent {
            id: "evt_ephemeral".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.text.delta".to_owned(),
            data: json!({ "sessionID": session }),
            durable: false,
            version: 1,
            created: 14,
        })
        .await
        .expect("ephemeral");
    assert_eq!(ephemeral, 0);

    let before = store
        .get_session(&session)
        .await
        .expect("get")
        .expect("present");
    store
        .append_event(NewEvent {
            id: "evt_unknown".to_owned(),
            aggregate_id: session.clone(),
            kind: "test.unknown".to_owned(),
            data: json!({ "sessionID": session, "payload": true }),
            durable: true,
            version: 3,
            created: 99,
        })
        .await
        .expect("unknown event");
    let after = store
        .get_session(&session)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(before["time"]["updated"], after["time"]["updated"]);

    let events = store.events_after(&session, 0, 100).await.expect("events");
    assert_eq!(
        events.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2, 4, 5]
    );
    assert_eq!(events[1].version, 2);
    assert_eq!(events[1].kind, "test.ping");
    assert_eq!(events[1].data["n"], 2);

    let tail = store
        .events_after(&session, 2, 100)
        .await
        .expect("events after");
    assert_eq!(
        tail.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![4, 5]
    );

    let duplicate = store
        .append_event(NewEvent {
            id: "evt_1".to_owned(),
            aggregate_id: session.clone(),
            kind: "test.ping".to_owned(),
            data: json!({}),
            durable: true,
            version: 1,
            created: 20,
        })
        .await;
    assert!(matches!(duplicate, Err(StoreError::Conflict(_))));

    let empty_kind = store
        .append_event(NewEvent {
            id: "evt_empty".to_owned(),
            aggregate_id: session.clone(),
            kind: String::new(),
            data: json!({}),
            durable: true,
            version: 1,
            created: 21,
        })
        .await;
    assert!(matches!(empty_kind, Err(StoreError::Invalid(_))));
}

#[tokio::test]
async fn delete_cascades_messages_inbox_children_and_events() {
    let store = Store::open_memory().await.expect("memory store");
    store
        .create_session(new_session("ses_root", "prj_1", "/tmp/one", 1_000))
        .await
        .expect("root");
    store
        .create_session(child_session("ses_kid", "ses_root", 2_000))
        .await
        .expect("kid");
    store
        .append_message(new_message("ses_kid", "msg_kid", "user", "hi", 2_100))
        .await
        .expect("message");
    store
        .enqueue(NewInbox {
            id: "msg_pending".to_owned(),
            session_id: "ses_root".to_owned(),
            kind: "user".to_owned(),
            payload: json!({ "text": "pending" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("inbox");
    store
        .append_event(NewEvent {
            id: "evt_kid".to_owned(),
            aggregate_id: "ses_kid".to_owned(),
            kind: "test.ping".to_owned(),
            data: json!({}),
            durable: true,
            version: 1,
            created: 2_200,
        })
        .await
        .expect("event");

    store.delete_session("ses_root").await.expect("delete");

    assert!(store.get_session("ses_root").await.expect("get").is_none());
    assert!(store.get_session("ses_kid").await.expect("get").is_none());
    assert!(
        store
            .list_messages(MessageQuery::new("ses_kid"))
            .await
            .expect("messages")
            .items
            .is_empty()
    );
    assert!(
        store
            .list_inbox("ses_root")
            .await
            .expect("inbox")
            .is_empty()
    );
    assert!(
        store
            .events_after("ses_kid", 0, 100)
            .await
            .expect("events")
            .is_empty()
    );

    // Deleting an unknown session is a no-op.
    store
        .delete_session("ses_absent")
        .await
        .expect("idempotent");
}

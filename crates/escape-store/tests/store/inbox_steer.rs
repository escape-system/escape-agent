use escape_store::{Delivery, MessageQuery, NewEvent, NewInbox, Store, StoreError};
use serde_json::json;

use super::{ids, new_message, seed_session};

#[tokio::test]
async fn promoting_the_same_inbox_item_twice_yields_one_message() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_promote_twice").await;
    store
        .enqueue(NewInbox {
            id: "msg_once".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "once" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue");

    let first = store
        .promote_inbox(&session, "msg_once")
        .await
        .expect("first promote")
        .expect("promoted message");
    assert_eq!(first["id"], "msg_once");

    let second = store
        .promote_inbox(&session, "msg_once")
        .await
        .expect("second promote");
    assert!(
        second.is_none(),
        "a re-delivered item must not materialize a second message"
    );

    let page = store
        .list_messages(MessageQuery {
            limit: 50,
            ..MessageQuery::new(&session)
        })
        .await
        .expect("messages");
    let matching = page
        .items
        .iter()
        .filter(|item| item["id"] == "msg_once")
        .count();
    assert_eq!(
        matching, 1,
        "one inbox item must produce exactly one transcript message"
    );
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());
}

#[tokio::test]
async fn enqueue_steer_materialises_the_message_in_one_transaction() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_steer_atomic").await;

    let item = store
        .enqueue_steer(NewInbox {
            id: "msg_steer_atomic".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "run this" }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue_steer");
    assert_eq!(item["id"], "msg_steer_atomic");
    assert_eq!(item["type"], "user");
    assert_eq!(item["delivery"], "steer");
    assert_eq!(item["payload"]["text"], "run this");
    assert!(item["time"]["created"].as_i64().unwrap() > 0);

    // The message is visible immediately, with the inbox `time.created` and
    // materialised delivery metadata (without peer source on user rows).
    let message = store
        .get_message(&session, "msg_steer_atomic")
        .await
        .expect("get message")
        .expect("materialised message");
    assert_eq!(message["type"], "user");
    assert_eq!(message["text"], "run this");
    assert_eq!(message["time"]["created"], item["time"]["created"]);
    assert_eq!(message["metadata"]["inboxID"], "msg_steer_atomic");
    assert_eq!(message["metadata"]["delivered"], false);
    assert!(message["metadata"].get("source").is_none());

    let fts_hits = store
        .search_messages_fts("run this", 10)
        .await
        .expect("fts search");
    assert_eq!(fts_hits.len(), 1);
    assert_eq!(fts_hits[0].message_id, "msg_steer_atomic");

    // The inbox row is the doorbell: the runtime consumes it instead of
    // promoting a second transcript row.
    let pending = store.list_inbox(&session).await.expect("list inbox");
    assert_eq!(ids(&pending), vec!["msg_steer_atomic"]);
}

#[tokio::test]
async fn enqueue_steer_rolls_back_both_rows_on_a_message_id_collision() {
    let store = Store::open_memory().await.expect("memory store");
    let owner = seed_session(&store, "ses_steer_owner").await;
    let target = seed_session(&store, "ses_steer_target").await;

    // `session_message.id` is a database-wide primary key, while `enqueue_steer`
    // only checks `session_inbox` for the duplicate. The message insert must
    // therefore be able to fail after the inbox insert succeeded — and when it
    // does, the transaction must leave no executable inbox row behind.
    store
        .append_message(new_message(
            &owner,
            "msg_steer_collision",
            "user",
            "seed",
            1_000,
        ))
        .await
        .expect("seed owner message");

    let error = store
        .enqueue_steer(NewInbox {
            id: "msg_steer_collision".to_owned(),
            session_id: target.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "must not run" }),
            delivery: Delivery::Steer,
        })
        .await
        .expect_err("cross-session message id collision must fail");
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
            .get_message(&target, "msg_steer_collision")
            .await
            .expect("target message")
            .is_none()
    );
    // The owner's row is untouched.
    assert_eq!(
        store
            .get_message(&owner, "msg_steer_collision")
            .await
            .expect("owner message")
            .expect("owner row")["text"],
        "seed"
    );
}

#[tokio::test]
async fn enqueue_steer_rejects_queue_delivery_and_unknown_kinds() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_steer_reject").await;

    let error = store
        .enqueue_steer(NewInbox {
            id: "msg_steer_queue".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "queued" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect_err("queue delivery must not materialise");
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());

    let error = store
        .enqueue_steer(NewInbox {
            id: "msg_steer_bogus".to_owned(),
            session_id: session.clone(),
            kind: "bogus".to_owned(),
            payload: json!({ "text": "x" }),
            delivery: Delivery::Steer,
        })
        .await
        .expect_err("unknown kind must be rejected");
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
}

#[tokio::test]
async fn legacy_peer_inbox_rows_are_surfaced_and_promoted_as_synthetic() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_peer_legacy").await;

    // `peer`/`observer` were accepted by `enqueue` before `talk` moved to
    // `synthetic`; a queued badge for such a row must decode against the
    // wire union and promote to a renderable message type.
    store
        .append_event(NewEvent {
            id: "evt_legacy_peer".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.inbox.enqueued".to_owned(),
            data: json!({
                "sessionID": session,
                "inboxID": "msg_legacy_peer",
                "item": {
                    "type": "peer",
                    "payload": {
                        "text": "hello from a sibling",
                        "from": "ses_sender",
                        "agent": "general",
                        "kind": "note",
                    },
                    "delivery": "queue",
                },
            }),
            durable: true,
            version: 1,
            created: 2_000,
        })
        .await
        .expect("legacy peer enqueued event");

    let pending = store.list_inbox(&session).await.expect("inbox");
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0]["type"], "synthetic", "{pending:?}");
    assert_eq!(pending[0]["payload"]["from"], "ses_sender");

    let promoted = store
        .promote_inbox(&session, "msg_legacy_peer")
        .await
        .expect("promote")
        .expect("promoted row");
    assert_eq!(promoted["type"], "synthetic", "{promoted:?}");
    assert_eq!(promoted["text"], "hello from a sibling");
    assert_eq!(promoted["from"], "ses_sender");
}

#[tokio::test]
async fn enqueue_steer_materialises_peer_and_observer_as_synthetic() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_steer_normalize").await;

    // `peer`/`observer` are accepted inbox kinds but not wire message types.
    // The admission transaction must normalize both the inbox row it persists
    // and the message row it materialises, exactly like `promote_inbox`.
    for (id, kind) in [
        ("msg_steer_peer", "peer"),
        ("msg_steer_observer", "observer"),
    ] {
        let item = store
            .enqueue_steer(NewInbox {
                id: id.to_owned(),
                session_id: session.clone(),
                kind: kind.to_owned(),
                payload: json!({ "text": format!("from {kind}"), "metadata": { "source": kind } }),
                delivery: Delivery::Steer,
            })
            .await
            .expect("enqueue_steer");
        assert_eq!(item["type"], "synthetic", "{item:?}");
        assert_eq!(item["payload"]["metadata"]["source"], kind);

        let message = store
            .get_message(&session, id)
            .await
            .expect("get message")
            .expect("materialised message");
        assert_eq!(message["type"], "synthetic", "{message:?}");
        assert_eq!(message["text"], format!("from {kind}"));
        assert_eq!(message["metadata"]["source"], kind);
    }

    let pending = store.list_inbox(&session).await.expect("list inbox");
    assert_eq!(ids(&pending), vec!["msg_steer_peer", "msg_steer_observer"]);
    assert!(
        pending
            .iter()
            .all(|row| row["type"].as_str() == Some("synthetic")),
        "{pending:?}"
    );
}

#[tokio::test]
async fn enqueue_steer_rejects_control_kinds_and_bad_metadata() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_steer_controls").await;

    for kind in ["compaction", "move"] {
        let error = store
            .enqueue_steer(NewInbox {
                id: format!("msg_steer_{kind}"),
                session_id: session.clone(),
                kind: kind.to_owned(),
                payload: json!({}),
                delivery: Delivery::Steer,
            })
            .await
            .expect_err("control kinds cannot be materialised");
        assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    }

    let error = store
        .enqueue_steer(NewInbox {
            id: "msg_steer_bad_meta".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "x", "metadata": "not an object" }),
            delivery: Delivery::Steer,
        })
        .await
        .expect_err("non-object metadata must be rejected");
    assert!(matches!(error, StoreError::Invalid(_)), "{error:?}");
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());
}

#[tokio::test]
async fn cancel_inbox_marks_undelivered_user_steer_and_promote_skips_cancelled() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_steer_cancel").await;

    store
        .enqueue_steer(NewInbox {
            id: "msg_steer_cancel".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "stop me" }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue_steer");

    assert!(
        store
            .cancel_inbox(&session, "msg_steer_cancel")
            .await
            .expect("cancel")
    );
    let kept = store
        .get_message(&session, "msg_steer_cancel")
        .await
        .expect("get")
        .expect("message kept");
    assert_eq!(kept["metadata"]["cancelled"], true);
    assert!(kept["metadata"]["cancelledAt"].as_i64().unwrap() > 0);
    assert_eq!(kept["metadata"]["delivered"], false);
    assert!(kept["metadata"].get("source").is_none());

    // A cancelled materialised row must not be flipped to delivered even if an
    // inbox doorbell is still present when `promote_inbox` runs.
    store
        .enqueue_steer(NewInbox {
            id: "msg_steer_pre_cancelled".to_owned(),
            session_id: session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "already cancelled", "metadata": { "cancelled": true } }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue pre-cancelled");
    assert!(
        store
            .promote_inbox(&session, "msg_steer_pre_cancelled")
            .await
            .expect("promote")
            .is_none()
    );
    let still_cancelled = store
        .get_message(&session, "msg_steer_pre_cancelled")
        .await
        .expect("get")
        .expect("message kept");
    assert_eq!(still_cancelled["metadata"]["cancelled"], true);
    assert_eq!(still_cancelled["metadata"]["delivered"], false);
    assert!(store.list_inbox(&session).await.expect("inbox").is_empty());
}

#[tokio::test]
async fn update_inbox_payload_validates_object_and_touches_session() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_update_payload").await;

    let bad = store
        .update_inbox_payload(&session, "msg_missing", &json!("nope"))
        .await
        .expect_err("non-object payload must be rejected");
    assert!(matches!(bad, StoreError::Invalid(_)), "{bad:?}");

    let missing = store
        .update_inbox_payload(&session, "msg_missing", &json!({ "text": "hi" }))
        .await
        .expect_err("missing inbox row must fail");
    assert!(matches!(missing, StoreError::NotFound(_)), "{missing:?}");

    store
        .enqueue(NewInbox {
            id: "msg_update_me".to_owned(),
            session_id: session.clone(),
            kind: "compaction".to_owned(),
            payload: json!({ "mode": "soft" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue");
    let before = store
        .get_session(&session)
        .await
        .expect("get session")
        .expect("present")["time"]["updated"]
        .as_i64()
        .unwrap();

    store
        .update_inbox_payload(&session, "msg_update_me", &json!({ "mode": "hard" }))
        .await
        .expect("update payload");
    let pending = store.list_inbox(&session).await.expect("list inbox");
    assert_eq!(pending[0]["payload"]["mode"], "hard");
    let after = store
        .get_session(&session)
        .await
        .expect("get session")
        .expect("present")["time"]["updated"]
        .as_i64()
        .unwrap();
    assert!(after >= before);
}

#[tokio::test]
async fn promote_inbox_indexes_fts_and_touches_session_with_now() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_promote_fts").await;

    store
        .append_event(NewEvent {
            id: "evt_old_enqueue".to_owned(),
            aggregate_id: session.clone(),
            kind: "session.inbox.enqueued".to_owned(),
            data: json!({
                "sessionID": session,
                "inboxID": "msg_old_prompt",
                "item": {
                    "type": "user",
                    "payload": { "text": "zephyrpromotetoken" },
                    "delivery": "queue",
                },
            }),
            durable: true,
            version: 1,
            created: 5_000,
        })
        .await
        .expect("seed old inbox row");

    let promoted = store
        .promote_inbox(&session, "msg_old_prompt")
        .await
        .expect("promote")
        .expect("promoted message");
    assert_eq!(promoted["id"], "msg_old_prompt");
    let updated = store
        .get_session(&session)
        .await
        .expect("get session")
        .expect("present")["time"]["updated"]
        .as_i64()
        .unwrap();
    assert!(
        updated > 5_000,
        "promote_inbox must touch session with current time, got {updated}"
    );
    let hits = store
        .search_messages_fts("zephyrpromotetoken", 10)
        .await
        .expect("fts search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, "msg_old_prompt");
}

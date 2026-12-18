//! Peer-message materialization: an inbox row and its transcript message are
//! committed together, promotion flips the delivery marker instead of inserting
//! a duplicate, and cancellation keeps a peer row with a cancelled marker.
//!
//! Every test uses its own in-memory database; no network and no real keys.

#[path = "inbox_materialize/basic.rs"]
mod basic;
#[path = "inbox_materialize/errors_and_events.rs"]
mod errors_and_events;

use escape_store::{Delivery, MessageQuery, NewInbox, NewSession, Order, Store};
use serde_json::{Value, json};

pub(crate) fn new_session(id: &str) -> NewSession {
    NewSession {
        id: id.to_owned(),
        parent_id: None,
        project_id: "prj_1".to_owned(),
        directory: "/tmp/one".to_owned(),
        title: Some(format!("title {id}")),
        agent: None,
        model: None,
        metadata: None,
        permissions: None,
        time_created: 1_000,
    }
}

pub(crate) async fn seed_session(store: &Store, id: &str) -> String {
    store
        .create_session(new_session(id))
        .await
        .expect("create session");
    id.to_owned()
}

pub(crate) fn peer_inbox(session: &str, id: &str, delivery: Delivery) -> NewInbox {
    NewInbox {
        id: id.to_owned(),
        session_id: session.to_owned(),
        kind: "synthetic".to_owned(),
        payload: json!({
            "text": "hello from a sibling",
            "from": "ses_sender",
            "agent": "general",
            "kind": "question",
            "metadata": { "source": "peer", "from": "ses_sender" },
        }),
        delivery,
    }
}

pub(crate) async fn messages(store: &Store, session: &str) -> Vec<Value> {
    store
        .list_messages(MessageQuery {
            limit: 100,
            order: Order::Asc,
            ..MessageQuery::new(session)
        })
        .await
        .expect("list messages")
        .items
}

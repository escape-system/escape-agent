//! Context boxes: tree sharing, create-or-update, append, kind validation,
//! expiry and soft deletion (`docs/25-context-boxes.md`).

mod basics;
mod project;
mod scopes;

use crate::support::{new_session, seed_session};
use escape_store::{NewBox, NewSession, NewSessionTree, Store};

pub(super) fn new_box(root: &str, key: &str, kind: &str, content: &str) -> NewBox {
    NewBox {
        root_id: root.to_owned(),
        owner_session: root.to_owned(),
        key: key.to_owned(),
        title: Some(format!("title {key}")),
        description: Some(format!("description {key}")),
        kind: kind.to_owned(),
        tags: Vec::new(),
        content: content.to_owned(),
    }
}

pub(super) async fn seed_tree(store: &Store) -> String {
    seed_session(store, "ses_root").await;
    store
        .create_session_with_tree(
            NewSession {
                parent_id: Some("ses_root".to_owned()),
                ..new_session("ses_child")
            },
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("child session");
    "ses_root".to_owned()
}

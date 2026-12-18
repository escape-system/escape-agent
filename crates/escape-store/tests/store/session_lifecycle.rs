use escape_store::{MessageQuery, Order, SessionPatch, SessionQuery, Store, StoreError};
use serde_json::json;
use tempfile::TempDir;

use super::{child_session, ids, new_message, new_session, seed_session};

#[tokio::test]
async fn file_store_lifecycle_and_reopen() {
    let directory = TempDir::new().expect("temp dir");
    let path = directory.path().join("nested").join("opencode.db");

    let store = Store::open(&path).await.expect("open file store");
    assert_eq!(store.path(), Some(path.as_path()));
    let created = store
        .create_session(new_session("ses_a", "prj_1", "/tmp/a", 1_000))
        .await
        .expect("create");
    assert_eq!(created["id"], "ses_a");
    assert_eq!(created["projectID"], "prj_1");
    assert_eq!(created["location"]["directory"], "/tmp/a");
    assert_eq!(created["time"]["created"], 1_000);
    store
        .append_message(new_message("ses_a", "msg_a", "user", "hello", 1_100))
        .await
        .expect("append");
    drop(store);

    assert!(path.exists(), "database file is created");
    let reopened = Store::open(&path).await.expect("reopen");
    let session = reopened
        .get_session("ses_a")
        .await
        .expect("get")
        .expect("session present after reopen");
    assert_eq!(session["title"], "title ses_a");
    let message = reopened
        .get_message("ses_a", "msg_a")
        .await
        .expect("get message")
        .expect("message present after reopen");
    assert_eq!(message["text"], "hello");
    assert_eq!(message["sessionID"], "ses_a");
}

#[tokio::test]
async fn session_crud_filters_and_pagination() {
    let store = Store::open_memory().await.expect("memory store");
    store
        .create_session(new_session("ses_parent", "prj_1", "/tmp/one", 1_000))
        .await
        .expect("parent");
    store
        .create_session(child_session("ses_child", "ses_parent", 2_000))
        .await
        .expect("child");
    store
        .create_session(new_session("ses_other", "prj_2", "/tmp/two", 3_000))
        .await
        .expect("other");

    let all = store
        .list_sessions(SessionQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .expect("list all");
    assert_eq!(
        ids(&all.items),
        vec!["ses_other", "ses_child", "ses_parent"]
    );
    assert_eq!(all.items[1]["parentID"], "ses_parent");

    let roots = store
        .list_sessions(SessionQuery {
            parent_id: Some(None),
            ..Default::default()
        })
        .await
        .expect("list roots");
    assert_eq!(ids(&roots.items), vec!["ses_other", "ses_parent"]);

    let children = store
        .list_sessions(SessionQuery {
            parent_id: Some(Some("ses_parent".to_owned())),
            ..Default::default()
        })
        .await
        .expect("list children");
    assert_eq!(ids(&children.items), vec!["ses_child"]);

    let by_directory = store
        .list_sessions(SessionQuery {
            directory: Some("/tmp/one".to_owned()),
            ..Default::default()
        })
        .await
        .expect("list directory");
    assert_eq!(ids(&by_directory.items), vec!["ses_child", "ses_parent"]);

    let by_project = store
        .list_sessions(SessionQuery {
            project: Some("prj_1".to_owned()),
            ..Default::default()
        })
        .await
        .expect("list project");
    assert_eq!(ids(&by_project.items), vec!["ses_child", "ses_parent"]);

    let searched = store
        .list_sessions(SessionQuery {
            search: Some("child".to_owned()),
            ..Default::default()
        })
        .await
        .expect("search");
    assert_eq!(ids(&searched.items), vec!["ses_child"]);

    let by_subpath = store
        .list_sessions(SessionQuery {
            subpath: Some("crates".to_owned()),
            ..Default::default()
        })
        .await
        .expect("list subpath");
    assert_eq!(by_subpath.items.len(), 0);

    // Ascending page of 2 plus the cursor chain (before any patch moves time_updated).
    let first = store
        .list_sessions(SessionQuery {
            limit: 2,
            order: Order::Asc,
            ..Default::default()
        })
        .await
        .expect("asc page");
    assert_eq!(ids(&first.items), vec!["ses_parent", "ses_child"]);
    assert!(first.cursor.previous.is_none());
    let next = first.cursor.next.expect("next cursor");
    let second = store
        .list_sessions(SessionQuery {
            cursor: Some(next),
            ..Default::default()
        })
        .await
        .expect("next page");
    assert_eq!(ids(&second.items), vec!["ses_other"]);
    assert!(second.cursor.previous.is_some());
    let back = store
        .list_sessions(SessionQuery {
            cursor: second.cursor.previous,
            ..Default::default()
        })
        .await
        .expect("previous page");
    assert_eq!(ids(&back.items), vec!["ses_parent", "ses_child"]);

    store
        .patch_session(
            "ses_parent",
            SessionPatch {
                title: Some("renamed parent".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch title");
    let renamed = store
        .get_session("ses_parent")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(renamed["title"], "renamed parent");

    store
        .patch_session(
            "ses_parent",
            SessionPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("archive");
    let archived = store
        .list_sessions(SessionQuery {
            archived: Some(true),
            ..Default::default()
        })
        .await
        .expect("list archived");
    assert_eq!(ids(&archived.items), vec!["ses_parent"]);
    let unarchived = store
        .list_sessions(SessionQuery {
            archived: Some(false),
            ..Default::default()
        })
        .await
        .expect("list unarchived");
    assert_eq!(ids(&unarchived.items), vec!["ses_other", "ses_child"]);

    let invalid = store
        .list_sessions(SessionQuery {
            cursor: Some("not-base64!!".to_owned()),
            ..Default::default()
        })
        .await;
    assert!(matches!(invalid, Err(StoreError::InvalidCursor(_))));
    let wrong_shape = store
        .list_sessions(SessionQuery {
            cursor: Some("e30".to_owned()),
            ..Default::default()
        })
        .await;
    assert!(matches!(wrong_shape, Err(StoreError::InvalidCursor(_))));

    store.delete_session("ses_parent").await.expect("delete");
    assert!(
        store
            .get_session("ses_parent")
            .await
            .expect("get")
            .is_none()
    );
    assert!(store.get_session("ses_child").await.expect("get").is_none());
    assert!(store.get_session("ses_other").await.expect("get").is_some());

    let missing = store
        .patch_session(
            "ses_missing",
            SessionPatch {
                title: Some("nope".to_owned()),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(missing, Err(StoreError::NotFound(_))));
}

#[tokio::test]
async fn list_sessions_excludes_peer_from_roots_and_includes_under_parent() {
    let store = Store::open_memory().await.expect("memory store");
    store
        .create_session(new_session("ses_parent", "prj_1", "/tmp/one", 1_000))
        .await
        .expect("parent");
    store
        .create_session(child_session("ses_child", "ses_parent", 2_000))
        .await
        .expect("child");
    store
        .create_session(new_session("ses_other", "prj_2", "/tmp/two", 3_000))
        .await
        .expect("other");

    // Peer coordinators sit at root level (`parent_id = None`, `metadata.peerID = ses_parent`):
    // `parent_id = Some(None)` excludes them from root lists while
    // `parent_id = Some(Some(ses_parent))` returns them alongside physical children.
    let mut peer = new_session("ses_peer", "prj_1", "/tmp/one", 4_000);
    peer.metadata = Some(json!({ "peerID": "ses_parent" }));
    store.create_session(peer).await.expect("peer");

    let roots = store
        .list_sessions(SessionQuery {
            parent_id: Some(None),
            ..Default::default()
        })
        .await
        .expect("list roots after peer");
    assert_eq!(ids(&roots.items), vec!["ses_other", "ses_parent"]);

    let children = store
        .list_sessions(SessionQuery {
            parent_id: Some(Some("ses_parent".to_owned())),
            ..Default::default()
        })
        .await
        .expect("list children with peer");
    assert_eq!(ids(&children.items), vec!["ses_peer", "ses_child"]);
}

#[tokio::test]
async fn message_pagination_both_directions() {
    let store = Store::open_memory().await.expect("memory store");
    let session = seed_session(&store, "ses_messages").await;
    for index in 0..5 {
        let kind = if index % 2 == 0 { "user" } else { "assistant" };
        store
            .append_message(new_message(
                &session,
                &format!("msg_{index}"),
                kind,
                &format!("body {index}"),
                1_000 + index,
            ))
            .await
            .expect("append message");
    }

    let first = store
        .list_messages(MessageQuery {
            limit: 2,
            ..MessageQuery::new(&session)
        })
        .await
        .expect("desc page");
    assert_eq!(ids(&first.items), vec!["msg_4", "msg_3"]);
    assert_eq!(first.items[0]["text"], "body 4");
    assert_eq!(first.items[0]["type"], "user");
    assert_eq!(first.items[1]["type"], "assistant");
    assert!(first.cursor.previous.is_none());
    let next = first.cursor.next.expect("next");

    let second = store
        .list_messages(MessageQuery {
            limit: 2,
            cursor: Some(next),
            ..MessageQuery::new(&session)
        })
        .await
        .expect("second page");
    assert_eq!(ids(&second.items), vec!["msg_2", "msg_1"]);
    assert!(second.cursor.previous.is_some());
    assert!(second.cursor.next.is_some());

    let previous = store
        .list_messages(MessageQuery {
            limit: 2,
            cursor: second.cursor.previous.clone(),
            ..MessageQuery::new(&session)
        })
        .await
        .expect("previous page");
    assert_eq!(ids(&previous.items), vec!["msg_4", "msg_3"]);

    let tail = store
        .list_messages(MessageQuery {
            limit: 2,
            cursor: second.cursor.next.clone(),
            ..MessageQuery::new(&session)
        })
        .await
        .expect("tail page");
    assert_eq!(ids(&tail.items), vec!["msg_0"]);
    assert!(tail.cursor.next.is_none());
    assert!(tail.cursor.previous.is_some());

    let ascending = store
        .list_messages(MessageQuery {
            limit: 5,
            order: Order::Asc,
            ..MessageQuery::new(&session)
        })
        .await
        .expect("asc page");
    assert_eq!(
        ids(&ascending.items),
        vec!["msg_0", "msg_1", "msg_2", "msg_3", "msg_4"]
    );

    let users = store
        .list_messages(MessageQuery {
            kind: Some("user".to_owned()),
            ..MessageQuery::new(&session)
        })
        .await
        .expect("kind filter");
    assert_eq!(ids(&users.items), vec!["msg_4", "msg_2", "msg_0"]);

    let invalid = store
        .list_messages(MessageQuery {
            cursor: Some("e30".to_owned()),
            ..MessageQuery::new(&session)
        })
        .await;
    assert!(matches!(invalid, Err(StoreError::InvalidCursor(_))));

    let missing_anchor = store
        .list_messages(MessageQuery {
            cursor: Some(oc_store_cursor_hack("msg_missing")),
            ..MessageQuery::new(&session)
        })
        .await
        .expect("missing anchor page");
    assert!(missing_anchor.items.is_empty());

    assert!(
        store
            .get_message(&session, "msg_nope")
            .await
            .expect("get")
            .is_none()
    );
    let updated = store
        .update_message(&session, "msg_0", json!({ "text": "edited" }))
        .await;
    assert!(updated.is_ok());
    let edited = store
        .get_message(&session, "msg_0")
        .await
        .expect("get")
        .expect("present");
    assert_eq!(edited["text"], "edited");
    let missing = store
        .update_message(&session, "msg_nope", json!({ "text": "x" }))
        .await;
    assert!(matches!(missing, Err(StoreError::NotFound(_))));
}

/// Builds a syntactically valid cursor pointing at a message that does not exist.
fn oc_store_cursor_hack(message_id: &str) -> String {
    use base64::Engine as _;
    let payload = format!(r#"{{"id":"{message_id}","order":"desc","direction":"next"}}"#);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
}

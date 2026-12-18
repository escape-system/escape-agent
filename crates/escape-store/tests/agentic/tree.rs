use escape_store::{NewEvent, NewSessionTree, Store, StoreError};
use serde_json::json;

use super::session;

#[tokio::test]
async fn session_tree_rows_and_status() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");
    store
        .create_session(session(
            "ses_child",
            Some("ses_root"),
            2_000,
            Some("general"),
            Some(json!({ "providerID": "anthropic", "id": "claude", "variant": "high" })),
        ))
        .await
        .expect("child");
    store
        .create_session(session("ses_grand", Some("ses_child"), 3_000, None, None))
        .await
        .expect("grand");

    let root = store
        .session_node("ses_root")
        .await
        .expect("node")
        .expect("root row");
    assert_eq!(root.id, "ses_root");
    assert_eq!(root.parent_id, None);
    assert_eq!(root.root_id, "ses_root");
    assert_eq!(root.depth, 0);
    assert_eq!(root.role, "primary");
    assert!(root.spawn_allowed);
    assert_eq!(root.child_count, 1);
    assert_eq!(root.agent, "engineer");
    assert_eq!(root.model, None);
    assert_eq!(root.status, "idle");

    let child = store
        .session_node("ses_child")
        .await
        .expect("node")
        .expect("child row");
    assert_eq!(child.parent_id.as_deref(), Some("ses_root"));
    assert_eq!(child.root_id, "ses_root");
    assert_eq!(child.depth, 1);
    assert_eq!(child.agent, "general");
    assert_eq!(child.model.as_deref(), Some("anthropic/claude#high"));
    assert_eq!(child.child_count, 1);

    let grand = store
        .session_node("ses_grand")
        .await
        .expect("node")
        .expect("grand row");
    assert_eq!(grand.depth, 2);
    assert_eq!(grand.root_id, "ses_root");
    assert!(
        store
            .session_node("ses_missing")
            .await
            .expect("node")
            .is_none()
    );

    let children = store.children("ses_root").await.expect("children");
    assert_eq!(
        children
            .iter()
            .map(|node| node.id.as_str())
            .collect::<Vec<_>>(),
        vec!["ses_child"]
    );
    assert!(
        store
            .children("ses_grand")
            .await
            .expect("children")
            .is_empty()
    );

    store
        .append_event(NewEvent {
            id: "evt_archive".to_owned(),
            aggregate_id: "ses_root".to_owned(),
            kind: "session.archived".to_owned(),
            data: json!({ "sessionID": "ses_root" }),
            durable: true,
            version: 1,
            created: 4_000,
        })
        .await
        .expect("archive");
    assert_eq!(
        store
            .session_node("ses_root")
            .await
            .expect("node")
            .expect("root row")
            .status,
        "archived"
    );
}

#[tokio::test]
async fn child_count_increment_clamps_and_reports_missing() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");

    store
        .increment_child_count("ses_root", 2)
        .await
        .expect("increment");
    assert_eq!(
        store
            .session_node("ses_root")
            .await
            .expect("node")
            .expect("row")
            .child_count,
        2
    );

    store
        .increment_child_count("ses_root", -10)
        .await
        .expect("clamped decrement");
    assert_eq!(
        store
            .session_node("ses_root")
            .await
            .expect("node")
            .expect("row")
            .child_count,
        0
    );

    let missing = store.increment_child_count("ses_missing", 1).await;
    assert!(matches!(missing, Err(StoreError::NotFound(_))));
}

#[tokio::test]
async fn create_session_with_tree_sets_columns_and_counts() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");

    let child = store
        .create_session_with_tree(
            session("ses_child", Some("ses_root"), 2_000, Some("general"), None),
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: false,
            },
        )
        .await
        .expect("child");
    assert_eq!(child["id"], "ses_child");

    let node = store
        .session_node("ses_child")
        .await
        .expect("node")
        .expect("child row");
    assert_eq!(node.root_id, "ses_root");
    assert_eq!(node.depth, 1);
    assert_eq!(node.role, "subagent");
    assert!(!node.spawn_allowed);
    let root = store
        .session_node("ses_root")
        .await
        .expect("node")
        .expect("root row");
    assert_eq!(root.child_count, 1);

    store
        .create_session_with_tree(
            session("ses_grand", Some("ses_child"), 3_000, None, None),
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 2,
                role: "coordinator".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("grandchild");
    let grand = store
        .session_node("ses_grand")
        .await
        .expect("node")
        .expect("grand row");
    assert_eq!(grand.depth, 2);
    assert_eq!(grand.role, "coordinator");
    assert_eq!(grand.root_id, "ses_root");
    assert_eq!(
        store
            .session_node("ses_child")
            .await
            .expect("node")
            .expect("child row")
            .child_count,
        1
    );
}

#[tokio::test]
async fn create_session_with_tree_rejects_invalid_input() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");
    store
        .create_session(session("ses_child", Some("ses_root"), 2_000, None, None))
        .await
        .expect("child");

    let duplicate = store
        .create_session_with_tree(
            session("ses_child", Some("ses_root"), 4_000, None, None),
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await;
    assert!(matches!(duplicate, Err(StoreError::Conflict(_))));
    assert_eq!(
        store
            .session_node("ses_root")
            .await
            .expect("node")
            .expect("root row")
            .child_count,
        1,
        "a failed create leaves the parent count untouched"
    );

    let wrong_depth = store
        .create_session_with_tree(
            session("ses_bad_depth", Some("ses_child"), 5_000, None, None),
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 5,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await;
    assert!(matches!(wrong_depth, Err(StoreError::Invalid(_))));
    assert_eq!(
        store
            .session_node("ses_child")
            .await
            .expect("node")
            .expect("child row")
            .child_count,
        0
    );

    let empty_root = store
        .create_session_with_tree(
            session("ses_bad_root", None, 6_000, None, None),
            NewSessionTree {
                root_id: "   ".to_owned(),
                depth: 0,
                role: "primary".to_owned(),
                spawn_allowed: true,
            },
        )
        .await;
    assert!(matches!(empty_root, Err(StoreError::Invalid(_))));

    let bad_role = store
        .create_session_with_tree(
            session("ses_bad_role", None, 7_000, None, None),
            NewSessionTree {
                root_id: "ses_bad_role".to_owned(),
                depth: 0,
                role: "wizard".to_owned(),
                spawn_allowed: true,
            },
        )
        .await;
    assert!(matches!(bad_role, Err(StoreError::Invalid(_))));
}

#[tokio::test]
async fn set_session_policy_updates_and_reports_missing() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");

    store
        .set_session_policy("ses_root", "coordinator", false)
        .await
        .expect("policy");
    let node = store
        .session_node("ses_root")
        .await
        .expect("node")
        .expect("root row");
    assert_eq!(node.role, "coordinator");
    assert!(!node.spawn_allowed);

    let missing = store
        .set_session_policy("ses_missing", "primary", true)
        .await;
    assert!(matches!(missing, Err(StoreError::NotFound(_))));
    let invalid = store.set_session_policy("ses_root", "wizard", true).await;
    assert!(matches!(invalid, Err(StoreError::Invalid(_))));
}

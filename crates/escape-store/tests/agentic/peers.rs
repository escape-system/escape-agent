use escape_store::{NewSessionTree, Store};
use serde_json::json;

use super::session;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn peer_sessions_appear_in_peers_session_tree_and_delete_cascade() {
    let store = Store::open_memory().await.expect("store");
    store
        .create_session(session("ses_root", None, 1_000, None, None))
        .await
        .expect("root");

    let mut org = session("ses_org", None, 2_000, Some("organizer"), None);
    org.metadata = Some(json!({ "peerID": "ses_root" }));
    store
        .create_session_with_tree(
            org,
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 0,
                role: "coordinator".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("peer organizer");

    let mut worker = session("ses_worker", Some("ses_root"), 3_000, Some("general"), None);
    worker.metadata = Some(json!({ "coordinatorID": "ses_org" }));
    store
        .create_session_with_tree(
            worker,
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("worker");

    store
        .create_session_with_tree(
            session("ses_sub", Some("ses_root"), 4_000, Some("general"), None),
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("depth1 sub");

    let mut sub_peer = session(
        "ses_sub_peer",
        Some("ses_root"),
        5_000,
        Some("organizer"),
        None,
    );
    sub_peer.metadata = Some(json!({ "peerID": "ses_sub" }));
    store
        .create_session_with_tree(
            sub_peer,
            NewSessionTree {
                root_id: "ses_root".to_owned(),
                depth: 1,
                role: "coordinator".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("depth1 peer");

    let org_node = store
        .session_node("ses_org")
        .await
        .expect("node")
        .expect("org row");
    assert_eq!(org_node.parent_id, None);
    assert_eq!(org_node.peer_id.as_deref(), Some("ses_root"));
    assert_eq!(org_node.depth, 0);
    assert_eq!(org_node.root_id, "ses_root");

    let root_peers = store.peers("ses_root").await.expect("peers");
    assert_eq!(
        root_peers.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        vec!["ses_org"]
    );

    let tree_ids: Vec<String> = store
        .session_tree("ses_root", 20)
        .await
        .expect("tree")
        .into_iter()
        .map(|n| n.id)
        .collect();
    for expected in [
        "ses_root",
        "ses_org",
        "ses_worker",
        "ses_sub",
        "ses_sub_peer",
    ] {
        assert!(
            tree_ids.iter().any(|id| id == expected),
            "missing {expected} in {tree_ids:?}"
        );
    }

    // Deleting `ses_sub` cascades to its `peerID` peer (`ses_sub_peer`) and
    // decrements `ses_root.child_count` by 2 (both were physical children of root).
    store.delete_session("ses_sub").await.expect("delete sub");
    assert!(store.get_session("ses_sub").await.expect("get").is_none());
    assert!(
        store
            .get_session("ses_sub_peer")
            .await
            .expect("get")
            .is_none()
    );
    assert_eq!(
        store
            .session_node("ses_root")
            .await
            .expect("node")
            .expect("root")
            .child_count,
        1
    );

    // Deleting `ses_root` cascades to both children and `ses_org` (`peerID`).
    store.delete_session("ses_root").await.expect("delete root");
    assert!(store.get_session("ses_org").await.expect("get").is_none());
    assert!(
        store
            .get_session("ses_worker")
            .await
            .expect("get")
            .is_none()
    );
}

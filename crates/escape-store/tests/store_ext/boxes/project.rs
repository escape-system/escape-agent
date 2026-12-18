use crate::support::new_session;
use escape_store::{
    BoxMetaPatch, BoxQuery, BoxSearchQuery, EditBox, NewSession, Store, StoreError, WriteBox,
};

use super::seed_tree;

#[tokio::test]
async fn project_boxes_require_description_survive_session_delete_and_isolate_projects() {
    let store = Store::open_memory().await.expect("memory store");
    let root = seed_tree(&store).await;
    store
        .create_session(NewSession {
            project_id: "prj_other".to_owned(),
            directory: "/tmp/other".to_owned(),
            ..new_session("ses_other_prj")
        })
        .await
        .expect("other project session");

    // Empty or missing description is rejected on project scope.
    let err = store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_1".to_owned()),
                scope: Some("project".to_owned()),
                key: "conventions".to_owned(),
                content: "Always use WAL mode.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect_err("project box without description must fail");
    assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");

    // Temporary project boxes are rejected.
    let err = store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_1".to_owned()),
                scope: Some("project".to_owned()),
                key: "conventions".to_owned(),
                description: Some("Coding rules".to_owned()),
                kind: Some("temporary".to_owned()),
                content: "Always use WAL mode.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect_err("temporary project box must fail");
    assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");

    // Secret guard rejects credential-like text on project boxes.
    let err = store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_1".to_owned()),
                scope: Some("project".to_owned()),
                key: "creds".to_owned(),
                description: Some("Secret test".to_owned()),
                content: "token AKIAIOSFODNN7EXAMPLE".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect_err("secret must be rejected");
    assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");

    // Create valid project box directly (without any session id) and in another project.
    let created = store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_1".to_owned()),
                scope: Some("project".to_owned()),
                key: "architecture".to_owned(),
                description: Some("Core crate boundaries and database invariants".to_owned()),
                tags: Some(vec!["arch".to_owned()]),
                content: "SQLite WAL is authoritative.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("project box created");
    assert_eq!(created["scope"], "project");
    assert_eq!(created["projectID"], "prj_1");
    assert!(created.get("rootID").is_none());
    assert_eq!(created["kind"], "stable");

    store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_other".to_owned()),
                scope: Some("project".to_owned()),
                key: "architecture".to_owned(),
                description: Some("Other project architecture".to_owned()),
                content: "Unrelated project notes.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("other project box");

    // Promote a tree box -> project box, then delete the creating session: project box must survive!
    store
        .write_box_scoped(
            WriteBox {
                root_id: root.clone(),
                owner_session: root.clone(),
                scope: Some("tree".to_owned()),
                key: "build-notes".to_owned(),
                description: Some("Workspace build and release notes".to_owned()),
                kind: Some("temporary".to_owned()),
                content: "Run cargo test --workspace before tagging.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("tree box");
    let promoted = store
        .update_box_meta(BoxMetaPatch {
            root_id: root.clone(),
            owner_session: root.clone(),
            scope: Some("tree".to_owned()),
            key: "build-notes".to_owned(),
            new_scope: Some("project".to_owned()),
            ..BoxMetaPatch::default()
        })
        .await
        .expect("promote to project");
    assert_eq!(promoted["scope"], "project");
    assert_eq!(promoted["kind"], "stable");
    assert_eq!(promoted["projectID"], "prj_1");
    assert!(promoted.get("rootID").is_none());

    // Edit project box directly by project_id + search across project.
    let edited = store
        .edit_box(EditBox {
            project_id: Some("prj_1".to_owned()),
            scope: Some("project".to_owned()),
            key: "architecture".to_owned(),
            find: "authoritative.".to_owned(),
            replace: "authoritative across restarts.".to_owned(),
            ..EditBox::default()
        })
        .await
        .expect("edit project box");
    assert_eq!(edited["revision"], 2);

    let hits = store
        .search_boxes(BoxSearchQuery {
            project_id: Some("prj_1".to_owned()),
            scope: Some("project".to_owned()),
            query: "restarts".to_owned(),
            ..BoxSearchQuery::default()
        })
        .await
        .expect("search project boxes");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["key"], "architecture");

    // Deleting the session tree must preserve project boxes while clearing tree boxes.
    store
        .delete_session(&root)
        .await
        .expect("delete creating session");
    let prj_list = store
        .list_boxes(BoxQuery {
            project_id: Some("prj_1".to_owned()),
            scope: Some("project".to_owned()),
            ..BoxQuery::default()
        })
        .await
        .expect("list project boxes");
    let keys: Vec<&str> = prj_list
        .items
        .iter()
        .filter_map(|item| item["key"].as_str())
        .collect();
    assert_eq!(keys, vec!["architecture", "build-notes"]);

    // Project isolation: prj_other only sees its own box.
    let other_list = store
        .list_boxes(BoxQuery {
            project_id: Some("prj_other".to_owned()),
            scope: Some("project".to_owned()),
            ..BoxQuery::default()
        })
        .await
        .expect("list other project");
    assert_eq!(other_list.items.len(), 1);
    assert_eq!(other_list.items[0]["content"], "Unrelated project notes.");

    // Delete by id removes only that project box.
    let id = promoted["id"].as_str().expect("id");
    assert!(store.delete_box_by_id(id).await.expect("delete by id"));
    assert!(!store.delete_box_by_id(id).await.expect("repeat delete"));
    assert_eq!(
        store
            .project_box_keys("prj_1")
            .await
            .expect("keys")
            .into_iter()
            .collect::<Vec<_>>(),
        vec!["architecture"]
    );
}

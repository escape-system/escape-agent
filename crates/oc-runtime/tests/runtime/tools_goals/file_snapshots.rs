//! File-tool authorization and pre-write snapshots for `write` and `patch`.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn patch_authorizes_every_target_and_a_denied_one_fails_the_call() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "patch",
                "call_patch",
                json!({
                    "patchText": "*** Begin Patch\n*** Add File: allowed.txt\n+allowed\n*** Add File: blocked.txt\n+blocked\n*** End Patch",
                    "expectation": expectation(),
                }),
            ),
            text_script("patch was denied"),
        ],
        Arc::new(AllowAll),
        json!({"permission": {"edit": {"*blocked.txt": "deny"}}}),
        None,
    )
    .await;
    harness.prompt("apply the patch").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    assert_eq!(failures[0]["executed"], false);
    assert!(
        failures[0]["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("blocked.txt")
    );
    assert!(
        !harness.work.join("allowed.txt").exists(),
        "authorization runs before any hunk is applied"
    );
    assert!(!harness.work.join("blocked.txt").exists());
}

#[tokio::test]
async fn write_snapshots_the_existing_file_before_overwriting_it() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_snap_write",
                json!({
                    "path": "hello.txt",
                    "content": "replaced\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("wrote it"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("replace the greeting").await;

    assert_eq!(
        std::fs::read_to_string(harness.work.join("hello.txt")).expect("written"),
        "replaced\n"
    );
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.path, path(&harness.work.join("hello.txt")));
    assert!(row.existed);
    assert!(!row.skipped);
    assert_eq!(row.content.as_deref(), Some(b"hello world\n".as_slice()));
    assert_eq!(row.tool_call_id, "call_snap_write");

    let messages = harness.messages().await;
    let assistant = assistants(&messages)[0];
    let id = assistant["id"].as_str().expect("assistant id");
    assert_eq!(row.message_id, id);
    let seq = harness
        .store
        .message_seq(&harness.session, id)
        .await
        .expect("seq")
        .expect("message exists");
    assert_eq!(row.seq, i64::try_from(seq).expect("fits"));
}

#[tokio::test]
async fn write_snapshots_a_missing_file_without_content() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_snap_new",
                json!({
                    "path": "fresh.txt",
                    "content": "brand new\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("created it"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("create a file").await;

    assert!(harness.work.join("fresh.txt").exists());
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].path, path(&harness.work.join("fresh.txt")));
    assert!(!rows[0].existed);
    assert!(!rows[0].skipped);
    assert!(rows[0].content.is_none());
}

#[tokio::test]
async fn patch_snapshots_every_target_before_applying() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "patch",
                "call_snap_patch",
                json!({
                    "patchText": "*** Begin Patch\n*** Add File: added.txt\n+new\n*** Update File: hello.txt\n@@\n-hello world\n+goodbye world\n*** End Patch",
                    "expectation": expectation(),
                }),
            ),
            text_script("patched"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("apply the patch").await;

    assert!(
        !harness.sink.has("session.tool.failed"),
        "{:?}",
        harness.sink.data("session.tool.failed")
    );
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let added = rows
        .iter()
        .find(|row| row.path == path(&harness.work.join("added.txt")))
        .expect("added row");
    let updated = rows
        .iter()
        .find(|row| row.path == path(&harness.work.join("hello.txt")))
        .expect("updated row");
    assert!(!added.existed);
    assert!(added.content.is_none());
    assert!(updated.existed);
    assert_eq!(
        updated.content.as_deref(),
        Some(b"hello world\n".as_slice())
    );
    assert!(rows.iter().all(|row| row.tool_call_id == "call_snap_patch"));
}

#[tokio::test]
async fn writes_outside_the_session_directory_are_not_snapshotted() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_snap_outside",
                json!({
                    "path": "../outside.txt",
                    "content": "external\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("wrote outside"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("write outside").await;

    let root = harness.work.parent().expect("temp root");
    assert!(root.join("outside.txt").exists());
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert!(rows.is_empty(), "{rows:?}");
}

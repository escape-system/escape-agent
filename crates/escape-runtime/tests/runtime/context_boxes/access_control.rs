//! Box tool access control: tree sharing, read-only/write-only agents, listing
//! visibility and session-scoped edit/search/meta permissions.

use std::sync::Arc;

use escape_store::{BoxQuery, Delivery, NewBox, NewInbox};
use serde_json::{Value, json};

use super::helpers::{box_tool, run_tool, wake_child_prompt};
use crate::support::*;

#[tokio::test]
async fn box_tools_are_shared_across_the_session_tree() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let child = create_child(&harness, &harness.session, "ses_box_child", "general").await;

    // The child writes; the root reads the same row.
    run_tool(
        &harness,
        &child,
        "box_write",
        json!({
            "key": "findings",
            "content": "chart-limits.js caps pages",
            "kind": "stable",
            "description": "exploration findings"
        }),
    )
    .await
    .expect("child writes a box");

    let listed = run_tool(&harness, &harness.session, "box_list", json!({}))
        .await
        .expect("root lists");
    assert!(listed.contains("findings"), "{listed}");
    assert!(listed.contains("exploration findings"), "{listed}");

    let read = run_tool(
        &harness,
        &harness.session,
        "box_read",
        json!({"key": "findings"}),
    )
    .await
    .expect("root reads");
    assert!(read.contains("chart-limits.js caps pages"), "{read}");

    // Write is create-or-update: an append from the root keeps one row.
    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({"key": "findings", "content": "second line", "append": true}),
    )
    .await
    .expect("root appends");
    let page = harness
        .store
        .list_boxes(BoxQuery {
            root_id: harness.session.clone(),
            ..BoxQuery::default()
        })
        .await
        .expect("rows");
    assert_eq!(page.items.len(), 1);
    assert_eq!(
        page.items[0]["content"],
        "chart-limits.js caps pages\nsecond line"
    );
    assert_eq!(page.items[0]["revision"], 2);

    // Delete hides the box from reads and the index.
    run_tool(
        &harness,
        &harness.session,
        "box_delete",
        json!({"key": "findings"}),
    )
    .await
    .expect("delete");
    assert!(
        run_tool(
            &harness,
            &harness.session,
            "box_read",
            json!({"key": "findings"})
        )
        .await
        .is_err(),
        "a deleted box cannot be read"
    );
    let after = run_tool(&harness, &harness.session, "box_list", json!({}))
        .await
        .expect("list after delete");
    assert!(!after.contains("findings"), "{after}");
}

#[tokio::test]
async fn explore_is_read_only_and_a_write_only_agent_cannot_list_boxes() {
    // The explore agent has a deny-all base and gets `box:read` explicitly.
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let explore = "ses_box_explore".to_owned();
    create_child(&harness, &harness.session, &explore, "explore").await;
    harness
        .store
        .enqueue(NewInbox {
            id: escape_types::MessageId::new().into_inner(),
            session_id: explore.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "hi", "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness.runtime.notify(&explore).await.expect("notify");
    harness
        .runtime
        .wait_idle(&explore, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    let names: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(
        names.contains(&"box_list") && names.contains(&"box_read"),
        "explore reads boxes: {names:?}"
    );
    assert!(
        !names.contains(&"box_write") && !names.contains(&"box_delete"),
        "explore must not write boxes: {names:?}"
    );

    // A custom agent that allows `box:write` and denies `box:read` is
    // write-only: the read tools are filtered out of its request.
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({
            "agents": {
                "writer": {
                    "permissions": [
                        {"action": "box:read", "resource": "*", "effect": "deny"}
                    ]
                }
            }
        }),
        None,
    )
    .await;
    let writer = "ses_box_writer".to_owned();
    create_child(&harness, &harness.session, &writer, "writer").await;
    harness
        .store
        .enqueue(NewInbox {
            id: escape_types::MessageId::new().into_inner(),
            session_id: writer.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "hi", "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    harness.runtime.notify(&writer).await.expect("notify");
    harness
        .runtime
        .wait_idle(&writer, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    let names: Vec<&str> = requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    assert!(
        names.contains(&"box_write") && names.contains(&"box_delete"),
        "the writer keeps box:write: {names:?}"
    );
    assert!(
        !names.contains(&"box_list") && !names.contains(&"box_read"),
        "the writer is denied box:read: {names:?}"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One scenario: per-key visibility on a small tree, then on a truncated page.
async fn box_list_hides_keys_the_caller_cannot_read() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({
            "agents": {
                "secretive": {
                    "permissions": [
                        {"action": "box:read", "resource": "secret*", "effect": "deny"}
                    ]
                }
            }
        }),
        None,
    )
    .await;
    let secretive =
        create_child(&harness, &harness.session, "ses_box_secretive", "secretive").await;
    for (key, content) in [
        ("decisions", "keep the wire shape"),
        ("secret-key", "do not leak"),
        ("scratch", "working note"),
    ] {
        harness
            .store
            .write_box(
                NewBox {
                    root_id: harness.session.clone(),
                    owner_session: harness.session.clone(),
                    key: key.to_owned(),
                    title: None,
                    description: Some(format!("{key} description")),
                    kind: "stable".to_owned(),
                    tags: Vec::new(),
                    content: content.to_owned(),
                },
                false,
            )
            .await
            .expect("box written");
    }

    // A caller allowed `box:read: *` sees every key.
    let root_list = run_tool(&harness, &harness.session, "box_list", json!({}))
        .await
        .expect("root lists");
    assert!(root_list.contains("secret-key"), "{root_list}");
    assert!(root_list.contains("3 box(es)"), "{root_list}");

    // The restricted agent sees the two allowed keys and neither the denied
    // key nor a count that includes it.
    let restricted = run_tool(&harness, &secretive, "box_list", json!({}))
        .await
        .expect("child lists");
    assert!(restricted.contains("decisions"), "{restricted}");
    assert!(restricted.contains("scratch"), "{restricted}");
    assert!(
        !restricted.contains("secret"),
        "a denied key is invisible in the listing: {restricted}"
    );
    assert!(restricted.contains("2 box(es)"), "{restricted}");

    // Metadata mirrors the text: no summary row for the denied key either.
    let result = box_tool(&harness, "box_list")
        .execute(&tool_context(&harness, &secretive), json!({}))
        .await
        .expect("list with metadata");
    let boxes = result
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("boxes"))
        .and_then(Value::as_array)
        .expect("boxes metadata");
    assert_eq!(boxes.len(), 2, "{boxes:?}");
    assert!(
        boxes.iter().all(|row| row["key"] != "secret-key"),
        "{boxes:?}"
    );

    // A filtered page must still report the truthful visible count and the
    // truncation notice. 100 `z…` keys plus one denied `secret-key` fill the
    // 100-row page; the denied row sorts first and is dropped, so the child
    // sees 99 while the store still has more rows than are listed.
    for index in 0..100 {
        harness
            .store
            .write_box(
                NewBox {
                    root_id: harness.session.clone(),
                    owner_session: harness.session.clone(),
                    key: format!("z{index:03}"),
                    title: None,
                    description: None,
                    kind: "stable".to_owned(),
                    tags: Vec::new(),
                    content: format!("filler {index}"),
                },
                false,
            )
            .await
            .expect("filler box");
    }
    let truncated = run_tool(&harness, &secretive, "box_list", json!({}))
        .await
        .expect("truncated list");
    assert!(
        truncated.contains("99 box(es)"),
        "the count only includes visible rows: {truncated}"
    );
    assert!(
        truncated.contains("more boxes exist than are listed"),
        "{truncated}"
    );

    let result = box_tool(&harness, "box_list")
        .execute(&tool_context(&harness, &secretive), json!({}))
        .await
        .expect("truncated list with metadata");
    assert_eq!(
        result
            .metadata
            .as_ref()
            .and_then(|meta| meta["hasMore"].as_bool()),
        Some(true)
    );
}

#[tokio::test]
async fn session_scoped_boxes_edit_search_meta_and_permissions_work() {
    let config = json!({
        "agents": {
            "restricted": {
                "mode": "subagent",
                "permissions": [
                    {"action": "box:read", "resource": "*", "effect": "allow"},
                    {"action": "box:read", "resource": "secret*", "effect": "deny"},
                    {"action": "box:write", "resource": "secret*", "effect": "deny"}
                ]
            }
        }
    });
    let harness = Harness::new(
        vec![text_script("ok"), text_script("ok2")],
        Arc::new(AllowAll),
        config,
        None,
    )
    .await;

    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({"key": "secret-keys", "content": "restricted data", "description": "hidden"}),
    )
    .await
    .expect("secret tree box");
    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({
            "key": "working", "scope": "session", "kind": "temporary",
            "tags": ["phase-1"], "description": "initial plan",
            "content": "step one\nstep two placeholder"
        }),
    )
    .await
    .expect("session box");

    harness.prompt("turn 1").await;
    let sys1 = harness.model.requests()[0].system.join("\n");
    assert!(sys1.contains("[temporary, session] working"), "{sys1}");
    assert!(sys1.contains("[stable] secret-keys"), "{sys1}");

    run_tool(
        &harness,
        &harness.session,
        "box_edit",
        json!({"key": "working", "scope": "session", "find": "step two placeholder", "replace": "step two concrete"}),
    )
    .await
    .expect("box_edit");
    run_tool(
        &harness,
        &harness.session,
        "box_meta",
        json!({"key": "working", "scope": "session", "new_scope": "tree", "kind": "stable", "tags": ["promoted"]}),
    )
    .await
    .expect("box_meta");

    let child = "ses_restricted_child".to_owned();
    create_child(&harness, &harness.session, &child, "restricted").await;
    wake_child_prompt(&harness, &child, "check boxes").await;

    let child_reqs = harness.model.requests();
    let child_sys = child_reqs.last().expect("child req").system.join("\n");
    assert!(child_sys.contains("working"), "{child_sys}");
    assert!(
        !child_sys.contains("secret-keys"),
        "denied key leaked: {child_sys}"
    );

    let search_out = run_tool(
        &harness,
        &child,
        "box_search",
        json!({"query": "restricted data"}),
    )
    .await
    .expect("search");
    assert!(
        !search_out.contains("secret-keys"),
        "denied key in search: {search_out}"
    );
    let rename_err = run_tool(
        &harness,
        &child,
        "box_meta",
        json!({"key": "working", "new_key": "secret-rename"}),
    )
    .await
    .expect_err("denied new_key must fail");
    assert!(rename_err.to_string().contains("denied"), "{rename_err}");
}

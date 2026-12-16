//! Nested-spawn depth policy: a `general` child may spawn a grandchild while
//! `explore` keeps its read-only tool set, and `max_depth` refuses deeper
//! spawns without creating a session.

use crate::support::*;

#[tokio::test]
async fn general_spawns_a_grandchild_while_explore_stays_read_only() {
    let harness = Harness::new(
        vec![
            tool_script("call_root", "general", "SPAWN_GRANDCHILD"),
            tool_script("call_child", "explore", "GRANDCHILD_OK"),
            text_script("GRANDCHILD_DONE"),
            text_script("CHILD_DONE"),
            text_script("ROOT_DONE"),
        ],
        nested_config(3),
    )
    .await;
    harness.prompt().await;

    let children = harness
        .store
        .children(&harness.session)
        .await
        .expect("children");
    assert_eq!(children.len(), 1, "the root spawned one general child");
    let child = &children[0];
    assert_eq!(child.agent, "general");
    assert_eq!(child.depth, 1);
    assert_eq!(child.parent_id.as_deref(), Some(harness.session.as_str()));
    assert!(child.spawn_allowed, "general may spawn under allow_spawn");

    let grandchildren = harness
        .store
        .children(&child.id)
        .await
        .expect("grandchildren");
    assert_eq!(
        grandchildren.len(),
        1,
        "the general child spawned a grandchild"
    );
    let grandchild = &grandchildren[0];
    assert_eq!(grandchild.agent, "explore");
    assert_eq!(grandchild.depth, 2, "the grandchild sits at depth 2");
    assert_eq!(grandchild.parent_id.as_deref(), Some(child.id.as_str()));
    assert_eq!(grandchild.root_id, harness.session);

    // Request order is deterministic: the foreground spawns are awaited.
    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        5,
        "root spawn, child spawn, grandchild answer, child answer, root answer"
    );
    let child_names = tool_names(&requests[1]);
    assert!(
        child_names.iter().any(|name| name == "subagent"),
        "general's built-in deny is gone, so `subagent` reaches its request: {child_names:?}"
    );
    let grandchild_names = tool_names(&requests[2]);
    assert!(
        !grandchild_names.iter().any(|name| name == "subagent"),
        "explore keeps its deny and never sees `subagent`: {grandchild_names:?}"
    );
    assert!(
        grandchild_names.iter().any(|name| name == "read"),
        "explore still sees its read-only tools: {grandchild_names:?}"
    );
    assert!(
        request_tool_result(&requests[3], 0).contains("GRANDCHILD_DONE"),
        "the child received the grandchild's final text"
    );
    let root_result = request_tool_result(&requests[4], 0);
    assert!(root_result.contains("CHILD_DONE"), "{root_result}");
    assert!(!root_result.contains("GRANDCHILD_DONE"), "{root_result}");
}

#[tokio::test]
async fn max_depth_refuses_the_next_spawn_without_creating_a_session() {
    let harness = Harness::new(
        vec![
            tool_script("call_root", "general", "SPAWN_TOO_DEEP"),
            tool_script("call_child", "explore", "GRANDCHILD_TOO_DEEP"),
            text_script("CHILD_DEPTH_BLOCKED"),
            text_script("ROOT_DEPTH_BLOCKED"),
        ],
        nested_config(1),
    )
    .await;
    harness.prompt().await;

    let children = harness
        .store
        .children(&harness.session)
        .await
        .expect("children");
    assert_eq!(children.len(), 1, "depth 1 is still allowed");
    let child = &children[0];
    assert_eq!(child.depth, 1);
    assert!(
        harness
            .store
            .children(&child.id)
            .await
            .expect("grandchildren")
            .is_empty(),
        "the depth-2 spawn must not create a session"
    );

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        4,
        "root spawn, child spawn, child answer, root answer"
    );
    let error = request_tool_result(&requests[2], 0);
    assert!(error.contains("SpawnForbiddenError"), "{error}");
    assert!(
        error.contains("spawn depth 2 exceeds max depth 1"),
        "the depth error names both numbers: {error}"
    );
    assert!(
        request_tool_result(&requests[3], 0).contains("CHILD_DEPTH_BLOCKED"),
        "the failed spawn is reported back to the root as a tool result"
    );
}

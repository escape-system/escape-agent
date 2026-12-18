//! Roster waits for settled children, stale-queue spin avoidance, and
//! `include_completed` filtering.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn roster_wait_seconds_waits_for_running_child_to_settle() {
    let harness = Harness::new(
        vec![text_script("done after spawn")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let spawn = subagent_tool(&harness, "subagent");
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "background worker",
                "prompt": "finish quickly",
                "background": true,
            }),
        )
        .await
        .expect("spawn background child");

    let roster = subagent_tool(&harness, "roster");
    let result = roster
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"wait_seconds": 10}),
        )
        .await
        .expect("roster with wait_seconds");
    let body: Value = serde_json::from_str(&result.output.expect("output")).expect("json");
    let children = body["children"].as_array().expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["status"], "completed");
    assert_eq!(body["wakeReason"], "child_settled");
}

#[tokio::test]
async fn roster_treats_completed_children_as_settled_and_avoids_stale_queue_spin() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let done_child = create_child(&harness, &harness.session, "ses_roster_done", "general").await;
    harness
        .store
        .mark_session_busy(&done_child, 1_000)
        .await
        .expect("mark child busy");
    harness
        .store
        .mark_session_idle(&done_child, 2_000, "succeeded")
        .await
        .expect("mark child completed");

    let roster = subagent_tool(&harness, "roster");
    let started = std::time::Instant::now();
    let result = roster
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"wait_seconds": 5}),
        )
        .await
        .expect("roster returns immediately for settled child");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "completed child must not stall roster(wait_seconds)"
    );
    let body: Value = serde_json::from_str(&result.output.expect("output")).expect("json");
    assert_eq!(body["wakeReason"], "no_active_children");
    assert_eq!(body["children"][0]["status"], "completed");
    assert_eq!(body["children"][0]["idleOutcome"], "succeeded");
    assert_eq!(body["counts"]["completed"], 1);
    assert_eq!(body["counts"]["busy"], 0);

    // Enqueue one `queue` item while a second child is busy: first `roster(wait_seconds=2)`
    // wakes once immediately with `callerInbox`; second `roster(wait_seconds=1)` does NOT
    // 0ms busy-spin on that same already-reported queue row.
    let busy_child = create_child(&harness, &harness.session, "ses_roster_busy", "general").await;
    harness
        .store
        .mark_session_busy(&busy_child, 3_000)
        .await
        .expect("mark child busy");
    harness
        .store
        .enqueue_materialized(&escape_store::NewInbox {
            id: "msg_stale_q".to_owned(),
            session_id: harness.session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({"text": "queued note", "metadata": {"source": "peer", "from": busy_child}}),
            delivery: escape_store::Delivery::Queue,
        })
        .await
        .expect("queue item");

    let first_start = std::time::Instant::now();
    let first = roster
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"wait_seconds": 2}),
        )
        .await
        .expect("first roster wakes on unseen queue");
    assert!(first_start.elapsed() < std::time::Duration::from_millis(800));
    let first_body: Value = serde_json::from_str(&first.output.expect("out")).expect("json");
    assert_eq!(first_body["wakeReason"], "inbox");
    assert_eq!(first_body["callerInbox"][0]["id"], "msg_stale_q");

    let second_start = std::time::Instant::now();
    let second = roster
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"wait_seconds": 1}),
        )
        .await
        .expect("second roster waits cleanly instead of 0ms spin");
    assert!(
        second_start.elapsed() >= std::time::Duration::from_millis(700),
        "already-reported queue row must not 0ms-spin roster: {:?}",
        second_start.elapsed()
    );
    let second_body: Value = serde_json::from_str(&second.output.expect("out")).expect("json");
    assert_eq!(second_body["wakeReason"], "timeout");
}

#[tokio::test]
async fn roster_include_completed_false_omits_settled_history_while_preserving_counts() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let done = create_child(&harness, &harness.session, "ses_roster_old_done", "general").await;
    harness
        .store
        .mark_session_busy(&done, 1_000)
        .await
        .expect("mark old done child busy");
    harness
        .store
        .mark_session_idle(&done, 2_000, "succeeded")
        .await
        .expect("finish old done child");
    let busy = create_child(
        &harness,
        &harness.session,
        "ses_roster_still_busy",
        "general",
    )
    .await;
    harness
        .store
        .mark_session_busy(&busy, 3_000)
        .await
        .expect("mark second child busy");

    let roster = subagent_tool(&harness, "roster");
    let full = roster
        .execute(&tool_context(&harness, &harness.session), json!({}))
        .await
        .expect("default roster");
    assert_eq!(full.metadata.as_ref().unwrap()["counts"]["total"], 2);
    assert_eq!(
        full.metadata.as_ref().unwrap()["children"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let filtered = roster
        .execute(
            &tool_context(&harness, &harness.session),
            json!({ "include_completed": false }),
        )
        .await
        .expect("filtered roster");
    let meta = filtered.metadata.expect("meta");
    assert_eq!(meta["counts"]["total"], 2);
    assert_eq!(meta["counts"]["completed"], 1);
    assert_eq!(meta["counts"]["busy"], 1);
    let children = meta["children"].as_array().expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(children[0]["id"], busy);
}

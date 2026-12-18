//! Compaction interaction with context boxes: `compact_context` queuing and
//! coalescing, caller-session targeting, and box survival across compactions.

use std::sync::Arc;

use escape_store::{Delivery, NewBox, NewInbox};
use serde_json::{Value, json};

use super::helpers::{
    box_tool, enqueue_compaction, run_tool, wait_compaction, wait_compaction_and_events,
};
use crate::support::*;

#[tokio::test]
async fn compact_context_enqueues_a_queued_row_instead_of_compacting_inline() {
    let harness = Harness::new(
        vec![text_script("## Objective\nscheduled handoff")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let message = run_tool(
        &harness,
        &harness.session,
        "compact_context",
        json!({"note": "transcript is long"}),
    )
    .await
    .expect("scheduled");
    assert!(message.contains("queued"), "{message}");

    let inbox = harness.inbox().await;
    assert_eq!(inbox.len(), 1, "one queued row: {inbox:?}");
    assert_eq!(inbox[0]["type"], "compaction");
    assert_eq!(inbox[0]["delivery"], "queue");
    assert_eq!(inbox[0]["payload"]["reason"], "manual");
    assert_eq!(inbox[0]["payload"]["note"], "transcript is long");
    assert!(
        harness
            .messages()
            .await
            .iter()
            .all(|row| row.get("type").and_then(Value::as_str) != Some("compaction")),
        "the tool must not compact inside its own call"
    );

    // The actor runs it at the next boundary.
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    let rows = wait_compaction(&harness, 1).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "completed");
}

/// One pending `compaction` row per session: a second `compact_context` joins
/// the queued request instead of stacking a duplicate.
///
/// The pending row is seeded directly through the store and never wakes the
/// actor, so both tool calls observe the same row and the assertion cannot race
/// the compaction itself.
#[tokio::test]
async fn compact_context_coalesces_onto_a_pending_row() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let pending_id = escape_types::MessageId::new().into_inner();
    let doorbells = harness.sink.count("session.inbox.enqueued");
    harness
        .store
        .enqueue(NewInbox {
            id: pending_id.clone(),
            session_id: harness.session.clone(),
            kind: "compaction".to_owned(),
            payload: json!({
                "time": {"created": escape_types::now_millis()},
                "status": "pending",
                "reason": "manual"
            }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("pending compaction");

    let tool = box_tool(&harness, "compact_context");
    for note in ["first ask", "second ask"] {
        let result = tool
            .execute(
                &tool_context(&harness, &harness.session),
                json!({ "note": note }),
            )
            .await
            .expect("a pending compaction is coalesced, not an error");
        let metadata = result.metadata.expect("coalescing reports its row");
        assert_eq!(metadata["coalesced"], true, "{note}: {metadata:?}");
        assert_eq!(metadata["inboxID"], pending_id, "{note}: {metadata:?}");
        let output = result.output.expect("output");
        assert!(output.contains(&pending_id), "{note}: {output}");
        assert!(output.contains("Coalesced"), "{note}: {output}");
    }

    let inbox = harness.inbox().await;
    assert_eq!(inbox.len(), 1, "no duplicate row: {inbox:?}");
    assert_eq!(inbox[0]["id"], pending_id);
    // The coalesced calls do not rewrite the queued request either.
    assert!(
        inbox[0]["payload"].get("note").is_none(),
        "the pending payload is untouched: {inbox:?}"
    );
    assert_eq!(
        harness.sink.count("session.inbox.enqueued"),
        doorbells,
        "a coalesced request emits no second doorbell"
    );
    assert!(
        harness
            .messages()
            .await
            .iter()
            .all(|row| row.get("type").and_then(Value::as_str) != Some("compaction")),
        "coalescing must not run the compaction inside the tool call"
    );
}

#[tokio::test]
async fn compact_context_tool_call_compacts_the_callers_own_session_at_the_next_boundary() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "compact_context",
                "call_compact",
                json!({"note": "self compaction", "expectation": expectation()}),
            ),
            text_script("queued the compaction"),
            text_script("## Objective\nself compaction handoff"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    // The tool runs through turn dispatch, exactly as the model would call it.
    // Its wake triggers the follow-up execution, which drains the queued row at
    // that next turn boundary.
    harness.prompt("compact this session").await;
    let rows = wait_compaction(&harness, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["status"], "completed");
    assert_eq!(rows[0]["reason"], "manual");
    assert!(
        rows[0]["summary"]
            .as_str()
            .is_some_and(|summary| !summary.trim().is_empty()),
        "{rows:?}"
    );
    // `harness.messages()` is scoped to the caller's session id, so the row
    // landing here proves the tool targeted the caller and nobody else.
    assert_eq!(harness.inbox().await.len(), 0);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn stable_boxes_survive_two_compactions_and_temporary_boxes_expire() {
    let harness = Harness::new(
        vec![
            text_script("## Objective\nfirst handoff"),
            text_script("## Objective\nsecond handoff"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"auto": false}}),
        None,
    )
    .await;
    harness
        .store
        .write_box(
            NewBox {
                root_id: harness.session.clone(),
                owner_session: harness.session.clone(),
                key: "facts".to_owned(),
                title: Some("durable facts".to_owned()),
                description: Some("constants that must survive compaction".to_owned()),
                kind: "stable".to_owned(),
                tags: Vec::new(),
                content: "CQG_HISTORY_DAYS=30".to_owned(),
            },
            false,
        )
        .await
        .expect("stable box");
    harness
        .store
        .write_box(
            NewBox {
                root_id: harness.session.clone(),
                owner_session: harness.session.clone(),
                key: "scratch".to_owned(),
                title: None,
                description: Some("working notes".to_owned()),
                kind: "temporary".to_owned(),
                tags: Vec::new(),
                content: "temporary note".to_owned(),
            },
            false,
        )
        .await
        .expect("temporary box");

    enqueue_compaction(&harness).await;
    let first = wait_compaction(&harness, 1).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["status"], "completed");

    // The summary request carries the box index, and only the index: content
    // must be loaded on demand with box_read. The index is injected into the
    // summary instruction, not the cached system prefix.
    let summary_request = &harness.model.requests()[0];
    let system = summary_request.system.join("\n");
    let prompt_text = summary_request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(escape_llm::ContentPart::as_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prompt_text.contains("<boxes"),
        "prompt index missing: {prompt_text}"
    );
    assert!(
        prompt_text.contains("[stable] facts"),
        "stable key missing from the index: {prompt_text}"
    );
    let everything = format!("{system}\n{prompt_text}");
    assert!(
        !everything.contains("CQG_HISTORY_DAYS=30"),
        "box content must not be inlined into the prompt"
    );

    // Temporary expired; stable untouched.
    assert!(
        harness
            .store
            .get_box(&harness.session, "scratch", false)
            .await
            .expect("read")
            .is_none(),
        "temporary boxes expire at compaction"
    );
    let expired = harness
        .store
        .get_box(&harness.session, "scratch", true)
        .await
        .expect("read expired")
        .expect("row kept for audit");
    let expiry = expired["timeExpired"].as_i64().expect("timestamp");
    let stable = harness
        .store
        .get_box(&harness.session, "facts", false)
        .await
        .expect("read stable")
        .expect("stable box survives");
    assert_eq!(stable["revision"], 1);
    assert!(stable.get("timeExpired").is_none());

    enqueue_compaction(&harness).await;
    let second = wait_compaction_and_events(&harness, 2).await;
    assert_eq!(second.len(), 2, "a second compaction committed");
    assert_eq!(second[1]["status"], "completed");

    // The fact is still available after two generations, and the second
    // compaction did not re-expire the already expired temporary box.
    let stable = harness
        .store
        .get_box(&harness.session, "facts", false)
        .await
        .expect("read")
        .expect("stable box survives two compactions");
    assert_eq!(stable["content"], "CQG_HISTORY_DAYS=30");
    let again = harness
        .store
        .get_box(&harness.session, "scratch", true)
        .await
        .expect("read expired")
        .expect("row");
    assert_eq!(again["timeExpired"].as_i64(), Some(expiry));
    assert_eq!(
        harness.sink.data("session.compaction.ended").len(),
        2,
        "both compactions published their lifecycle end"
    );
}

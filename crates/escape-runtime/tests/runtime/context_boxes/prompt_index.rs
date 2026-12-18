//! Box prompt index: pinned-prefix stability, truncation reporting and the
//! cleared notice after deleting all boxes.

use std::sync::Arc;

use escape_store::{Delivery, NewBox, NewInbox};
use serde_json::json;

use super::helpers::run_tool;
use crate::support::*;

#[tokio::test]
async fn box_writes_do_not_bust_the_pinned_instruction_prefix() {
    let harness = Harness::new(
        vec![
            text_script("first"),
            text_script("second"),
            text_script("third"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    // The box exists before the first execution, so the epoch pins an index.
    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({"key": "early", "content": "known at epoch start"}),
    )
    .await
    .expect("write");
    harness.prompt("one").await;
    let first_system = harness.model.requests()[0].system.clone();
    assert!(
        first_system.join("\n").contains("[stable] early"),
        "the epoch prefix carries the box index"
    );

    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({"key": "late", "content": "created mid-epoch"}),
    )
    .await
    .expect("write");

    harness.prompt("two").await;
    let second = &harness.model.requests()[1];
    assert_eq!(
        second.system, first_system,
        "a mid-epoch box write must not rewrite the cached prefix"
    );
    let tail_has_index = second.messages.iter().any(|message| {
        message
            .content
            .iter()
            .filter_map(escape_llm::ContentPart::as_text)
            .any(|text| text.contains("[stable] late"))
    });
    assert!(
        tail_has_index,
        "the change is delivered as a tail supplement"
    );

    // A new actor epoch renders the fresh index into the prefix.
    let restart = harness.restart();
    harness
        .store
        .enqueue(NewInbox {
            id: escape_types::MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "three", "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueued");
    restart.notify(&harness.session).await.expect("notify");
    restart
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");
    let third = harness
        .model
        .requests()
        .last()
        .expect("third request")
        .system
        .join("\n");
    assert!(third.contains("[stable] late"), "{third}");
    assert!(third.contains("[stable] early"), "{third}");
}

#[tokio::test]
async fn the_index_reports_more_boxes_than_it_shows() {
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    for index in 0..105 {
        harness
            .store
            .write_box(
                NewBox {
                    root_id: harness.session.clone(),
                    owner_session: harness.session.clone(),
                    key: format!("k{index:03}"),
                    title: None,
                    description: Some(format!("box {index}")),
                    kind: "stable".to_owned(),
                    tags: Vec::new(),
                    content: format!("body {index}"),
                },
                false,
            )
            .await
            .expect("box written");
    }
    harness.prompt("render the index").await;
    let system = harness.model.requests()[0].system.join("\n");
    let rendered = system
        .lines()
        .filter(|line| line.starts_with("- [stable]") || line.starts_with("- [temporary]"))
        .count();
    assert_eq!(rendered, 100, "the index shows exactly its cap: {system}");
    let notice = system
        .lines()
        .find(|line| line.contains("more boxes"))
        .unwrap_or_else(|| panic!("truncation notice missing: {system}"));
    assert!(notice.contains("1 more boxes"), "{notice}");
}

#[tokio::test]
async fn deleting_all_boxes_emits_empty_notice_once_and_unpins() {
    let harness = Harness::new(
        vec![text_script("ok"), text_script("ok2"), text_script("ok3")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({"key": "ephemeral", "kind": "temporary", "content": "temp note"}),
    )
    .await
    .expect("write");

    harness.prompt("turn 1").await;
    assert!(
        harness.model.requests()[0]
            .system
            .join("\n")
            .contains("ephemeral")
    );

    run_tool(
        &harness,
        &harness.session,
        "box_delete",
        json!({"key": "ephemeral"}),
    )
    .await
    .expect("delete");

    harness.prompt("turn 2 after deleting all boxes").await;
    let reqs_after_del = harness.model.requests();
    let req2 = &reqs_after_del[reqs_after_del.len() - 1];
    let req2_text: String = req2
        .messages
        .iter()
        .flat_map(|m| m.content.iter().filter_map(|p| p.as_text()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        req2_text.contains("status=\"empty\""),
        "turn 2 must receive cleared notice once: {req2_text}"
    );
    assert!(
        !req2.system.join("\n").contains("ephemeral"),
        "stale deleted boxes must stop being pinned in system prompt"
    );

    harness.prompt("turn 3 steady empty").await;
    let reqs_steady = harness.model.requests();
    assert!(
        reqs_steady.len() > reqs_after_del.len(),
        "turn 3 must send a new model request (before={}, after={}, events={:?})",
        reqs_after_del.len(),
        reqs_steady.len(),
        harness.sink.kinds()
    );
    let req3 = reqs_steady.last().expect("req3");
    let req3_last: String = req3
        .messages
        .last()
        .into_iter()
        .flat_map(|m| m.content.iter().filter_map(|p| p.as_text()))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !req3_last.contains("status=\"empty\""),
        "turn 3 must not repeat empty boxes notice: {req3_last}"
    );
}

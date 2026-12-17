//! `talk` delivery semantics to and from the peer coordinator.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::super::session_messages;
use super::helpers::enable_l4;
use crate::support::*;

#[tokio::test]
async fn talk_to_coordinator_wakes_caller_when_coordinator_stops_without_talk() {
    let harness = Harness::new(
        vec![
            text_script("wave 1 done"),
            text_script("root saw wave 1"),
            text_script("wave 2 synthesis"),
            text_script("root resumed after wave 2"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");

    let spawned = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord wave 1",
                "prompt": "run wave 1",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = spawned.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after wave 1");

    // Wave 2 triggered via `talk` instead of `subagent(sessionID=...)`: when
    // organizer finishes with final text and never calls `talk` back, the
    // talk-reply watcher must still deliver the synthesis and wake root.
    talk.execute(
        &tool_context(&harness, &harness.session),
        json!({
            "to": org_id,
            "kind": "question",
            "text": "run wave 2",
        }),
    )
    .await
    .expect("talk wave 2 to organizer");

    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after wave 2 delivery");

    let root_msgs = session_messages(&harness.store, &harness.session).await;
    let wave2_deliveries: Vec<&Value> = root_msgs
        .iter()
        .filter(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/source").and_then(Value::as_str) == Some("subagent")
                && m.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains("wave 2 synthesis"))
        })
        .collect();
    assert_eq!(
        wave2_deliveries.len(),
        1,
        "expected watcher to deliver wave 2 synthesis once: {root_msgs:?}"
    );
}

#[tokio::test]
async fn talk_to_coordinator_does_not_double_deliver_when_coordinator_talks_back() {
    let harness = Harness::new(
        vec![
            text_script("wave 1 done"),
            text_script("root saw wave 1"),
            named_tool_script(
                "talk",
                "call_org_reply",
                json!({"kind": "answer", "text": "explicit wave 2 reply"}),
            ),
            text_script("wave 2 silent tail"),
            text_script("root saw explicit reply"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");

    let spawned = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord wave 1",
                "prompt": "run wave 1",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = spawned.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after wave 1");

    talk.execute(
        &tool_context(&harness, &harness.session),
        json!({
            "to": org_id,
            "kind": "question",
            "text": "run wave 2",
        }),
    )
    .await
    .expect("talk wave 2 to organizer");

    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after explicit reply");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let root_msgs = session_messages(&harness.store, &harness.session).await;
    assert!(
        root_msgs.iter().any(|m| {
            m.pointer("/metadata/source").and_then(Value::as_str) == Some("peer")
                && m.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t == "explicit wave 2 reply")
        }),
        "expected explicit talk reply on root: {root_msgs:?}"
    );
    let subagent_deliveries = root_msgs
        .iter()
        .filter(|m| m.pointer("/metadata/source").and_then(Value::as_str) == Some("subagent"))
        .count();
    assert_eq!(
        subagent_deliveries, 1,
        "watcher must skip duplicate wave 2 envelope when organizer already replied via talk: {root_msgs:?}"
    );
}

#[tokio::test]
async fn talk_defaults_omitted_kind_and_accepts_message_alias() {
    let harness = Harness::new(
        vec![
            text_script("first ok"),
            text_script("root ok 1"),
            text_script("note 1 ack"),
            text_script("root note 1 ack"),
            text_script("note 2 ack"),
            text_script("root note 2 ack"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");
    let talk = subagent_tool(&harness, "talk");

    let created = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "coord",
                "prompt": "Start coordinator",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = created.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let note1 = talk
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "to": org_id,
                "message": "ping without kind or text key",
            }),
        )
        .await
        .expect("talk defaults omitted kind and accepts message alias");
    assert_eq!(
        note1.output.as_deref(),
        Some(format!("note delivered to {org_id}").as_str())
    );
    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after note 1");

    let note2 = talk
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "to": org_id,
                "kind": "message",
                "text": "kind=message alias",
            }),
        )
        .await
        .expect("talk normalizes kind=message to note");
    assert_eq!(
        note2.output.as_deref(),
        Some(format!("note delivered to {org_id}").as_str())
    );
    harness
        .wait_for_events("session.execution.succeeded", 6)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after note 2");
}

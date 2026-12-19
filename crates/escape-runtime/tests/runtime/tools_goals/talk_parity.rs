//! Peer `talk` and `session_write` event materialization and reply correlation parity.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn talk_publishes_the_peer_message_event_after_the_inbox_row() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"siblings": {"enabled": true}}}),
        None,
    )
    .await;
    let a = create_child(&harness, &harness.session, "ses_peer_a", "general").await;
    let b = create_child(&harness, &harness.session, "ses_peer_b", "general").await;
    grant_peer(&harness, &a, &b).await;
    let tool = subagent_tool(&harness, "talk");
    tool.execute(
        &tool_context(&harness, &a),
        json!({
            "to": b,
            "kind": "question",
            "text": "status?",
            "request_reply": true,
        }),
    )
    .await
    .expect("siblings may talk");

    let events = harness.sink.data("subagent.peer.message");
    assert_eq!(events.len(), 1, "talk publishes exactly one event");
    let data = &events[0];
    assert_eq!(data["sessionID"], b.as_str());
    assert_eq!(data["from"], a.as_str());
    assert_eq!(data["agent"], "general");
    assert_eq!(data["kind"], "question");
    assert_eq!(data["text"], "status?");
    assert_eq!(data["requestReply"], true);

    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    assert_eq!(inbox.len(), 1);
    assert_eq!(data["messageID"], inbox[0]["id"]);

    let envelope = harness
        .sink
        .events
        .lock()
        .expect("events")
        .iter()
        .find(|event| event.kind == "subagent.peer.message")
        .cloned()
        .expect("peer message envelope");
    assert!(envelope.durable.is_none(), "peer messages are ephemeral");
    let directory = path(&harness.work);
    assert_eq!(
        envelope
            .location
            .as_ref()
            .map(|location| location.directory.as_str()),
        Some(directory.as_str()),
        "location is the target session directory"
    );
}

#[tokio::test]
async fn peer_reply_to_round_trips_and_is_omitted_when_absent() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"siblings": {"enabled": true}}}),
        None,
    )
    .await;
    let a = create_child(&harness, &harness.session, "ses_reply_a", "general").await;
    let b = create_child(&harness, &harness.session, "ses_reply_b", "general").await;
    grant_peer(&harness, &a, &b).await;

    subagent_tool(&harness, "talk")
        .execute(
            &tool_context(&harness, &a),
            json!({
                "to": b,
                "kind": "question",
                "text": "status?",
                "reply_to": "msg_question_1",
            }),
        )
        .await
        .expect("question with a reply target");

    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    let asked = inbox[0]["id"].as_str().expect("inbox id").to_owned();
    let materialized = harness
        .store
        .get_message(&b, &asked)
        .await
        .expect("read materialized")
        .expect("materialized row");
    // Caller-supplied correlation, echoed into the transcript row the timeline
    // reads; never invented server-side.
    assert_eq!(materialized["metadata"]["replyTo"], "msg_question_1");
    assert!(
        !serde_json::to_string(&materialized)
            .expect("json")
            .contains("\"replyTo\":null"),
        "optional fields are omitted, never null"
    );

    // `session_write` has the same parity, and omits the key when no target is
    // named.
    subagent_tool(&harness, "session_write")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"session_id": b, "text": "keep going", "delivery": "queue"}),
        )
        .await
        .expect("write without a reply target");
    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    let wrote = inbox
        .iter()
        .find(|item| item["payload"]["text"] == "keep going")
        .expect("write row")
        .clone();
    assert_eq!(wrote["payload"]["metadata"]["kind"], "note");
    assert!(
        wrote["payload"]["metadata"].get("replyTo").is_none(),
        "absent reply target omits the key: {wrote:?}"
    );
    let wrote_id = wrote["id"].as_str().expect("write id").to_owned();
    let wrote_row = harness
        .store
        .get_message(&b, &wrote_id)
        .await
        .expect("read write")
        .expect("materialized write");
    assert!(wrote_row["metadata"].get("replyTo").is_none());

    // A non-default `kind` and a reply target round-trip through
    // `session_write` exactly as they do through `talk`.
    subagent_tool(&harness, "session_write")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "session_id": b,
                "text": "done",
                "kind": "answer",
                "reply_to": asked,
            }),
        )
        .await
        .expect("answer with a reply target");
    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    let answer = inbox
        .iter()
        .find(|item| item["payload"]["text"] == "done")
        .expect("answer row")
        .clone();
    assert_eq!(answer["payload"]["metadata"]["kind"], "answer");
    assert_eq!(answer["payload"]["metadata"]["replyTo"], asked.as_str());
    assert_eq!(answer["payload"]["kind"], "answer");

    // An unknown kind is rejected before anything is written. Capture the
    // pending inbox immediately before the call because the woken target actor
    // may drain/promote earlier peer rows at any time.
    let inbox_before = harness.store.list_inbox(&b).await.expect("inbox").len();
    let error = subagent_tool(&harness, "session_write")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"session_id": b, "text": "nope", "kind": "broadcast"}),
        )
        .await
        .expect_err("unknown kinds are rejected");
    assert!(error.message.contains("kind must be"), "{}", error.message);
    assert_eq!(
        harness.store.list_inbox(&b).await.expect("inbox").len(),
        inbox_before,
        "the rejected write created no row"
    );
    assert_no_transcript_text(&harness, &b, "nope").await;
}

async fn assert_no_transcript_text(harness: &Harness, session: &str, text: &str) {
    let transcript = harness
        .store
        .list_messages(escape_store::MessageQuery {
            session_id: session.to_owned(),
            limit: 200,
            order: escape_store::Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("messages");
    assert!(
        transcript.items.iter().all(|row| {
            row.get("payload")
                .unwrap_or(row)
                .get("text")
                .and_then(|value| value.as_str())
                != Some(text)
        }),
        "the rejected write must not materialize a transcript row with {text:?}"
    );
}

async fn grant_peer(harness: &Harness, sender: &str, target: &str) {
    harness
        .store
        .patch_session(
            sender,
            escape_store::SessionPatch {
                metadata: Some(json!({"subagent": {"allowPeers": [target]}})),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("grant allow_peers");
}

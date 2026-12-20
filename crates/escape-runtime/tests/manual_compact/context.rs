//! Context retention and ordering across compaction: the active turn is kept
//! in the next request, and steered compaction outranks queued prompts.

use std::time::Duration;

use escape_store::{Delivery, NewInbox, NewMessage};
use escape_types::MessageId;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn compaction_keeps_the_active_turn_in_the_next_context() {
    let harness = Harness::new(vec![
        text_script("## Objective\nhandoff summary"),
        text_script("after response"),
    ])
    .await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_keep_user".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"text": "please keep this context", "time": {"created": now}}),
            time_created: now,
        })
        .await
        .expect("keep user");
    harness
        .store
        .append_message(NewMessage {
            id: "msg_keep_assistant".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now, "streamed": now, "completed": now},
                "content": [{"type": "text", "text": "kept answer"}],
                "finish": "stop"
            }),
            time_created: now,
        })
        .await
        .expect("keep assistant");

    harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    let completed = rows
        .iter()
        .find(|row| row["status"] == "completed")
        .expect("completed compaction");
    assert_eq!(completed["keepID"], "msg_keep_user", "{completed}");

    let inbox = MessageId::new().into_inner();
    harness
        .store
        .enqueue(NewInbox {
            id: inbox,
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "next step", "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("next prompt");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify next");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    let last = requests.last().expect("next request");
    let texts: Vec<String> = last
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| part.as_text().map(str::to_owned))
        .collect();
    let summary = texts
        .iter()
        .position(|text| text.contains("handoff summary"))
        .expect("summary present");
    let kept = texts
        .iter()
        .position(|text| text.contains("please keep this context"))
        .expect("retained prompt");
    let next = texts
        .iter()
        .position(|text| text.contains("next step"))
        .expect("next prompt");
    assert!(summary < kept && kept < next, "{texts:?}");
}

#[tokio::test]
async fn steered_compaction_outranks_already_queued_user_prompts_when_idle() {
    let harness = Harness::new(vec![
        text_script("## Objective\nhandoff summary before queued work"),
        text_script("ran queued prompt after compaction"),
    ])
    .await;

    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_old_turn".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"time": {"created": now}, "text": "older background context"}),
            time_created: now,
        })
        .await
        .expect("old message");

    // Enqueue a queued prompt FIRST, then a steered compaction SECOND.
    let queued_id = MessageId::new().into_inner();
    harness
        .store
        .enqueue(NewInbox {
            id: queued_id,
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": "queued user work", "time": {"created": now + 1}}),
            delivery: Delivery::Queue,
        })
        .await
        .expect("queued prompt");
    harness.enqueue_compaction_steered().await;

    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2, "compaction first, queued prompt second");
    let first_has_summary_instr = requests[0].messages.iter().any(|m| {
        m.content
            .iter()
            .filter_map(|p| p.as_text())
            .any(|t| t.contains("handoff summary"))
    });
    assert!(
        first_has_summary_instr,
        "first request must be compaction before queued user prompt"
    );
    let second_has_summary_and_queued = {
        let joined: String = requests[1]
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|p| p.as_text())
            .collect::<Vec<_>>()
            .join("\n");
        joined.contains("handoff summary before queued work") && joined.contains("queued user work")
    };
    assert!(
        second_has_summary_and_queued,
        "queued prompt must run after compaction with summary present"
    );
}

#[tokio::test]
async fn compaction_strips_images_and_documents_on_first_attempt() {
    let harness = Harness::new(vec![text_script("## Objective\nsummarized without media")]).await;
    let now = escape_types::now_millis();
    let jpeg_b64 = "/9j/4AAQSkZJRg==";
    let pdf_b64 = "JVBERi0xLjQK";
    harness
        .store
        .append_message(NewMessage {
            id: "msg_media_turn".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({
                "text": "summarize these files",
                "time": {"created": now},
                "files": [
                    {
                        "name": "shot.jpg",
                        "mime": "image/jpeg",
                        "data": jpeg_b64,
                        "source": {"type": "inline"}
                    },
                    {
                        "name": "spec.pdf",
                        "mime": "application/pdf",
                        "data": pdf_b64,
                        "source": {"type": "inline"}
                    }
                ]
            }),
            time_created: now,
        })
        .await
        .expect("media message");

    harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert!(rows.iter().any(|row| row["status"] == "completed"));

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        1,
        "compaction should succeed on first attempt"
    );
    let has_raw_media = requests[0].messages.iter().any(|msg| {
        msg.content.iter().any(|part| {
            matches!(
                part,
                escape_llm::ContentPart::Image { .. } | escape_llm::ContentPart::Document { .. }
            )
        })
    });
    assert!(
        !has_raw_media,
        "first compaction attempt must strip Image/Document parts: {:?}",
        requests[0].messages
    );
    let joined: String = requests[0]
        .messages
        .iter()
        .flat_map(|msg| msg.content.iter())
        .filter_map(escape_llm::ContentPart::as_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("[omitted image/jpeg attachment")
            && joined.contains("[omitted application/pdf document"),
        "expected omission placeholders in first compaction request: {joined}"
    );
}

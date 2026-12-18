//! Graded compaction: a `full` clean-slate run omits `keepID` while preserving
//! the caller's instruction note.

use std::time::Duration;

use escape_store::{Delivery, NewInbox, NewMessage};
use escape_types::MessageId;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn graded_full_compaction_omits_keep_id_and_preserves_note() {
    let harness = Harness::new(vec![text_script("## Objective\nfull clean-slate summary")]).await;
    let now = escape_types::now_millis();
    for (idx, text) in ["first historical turn", "second historical turn"]
        .into_iter()
        .enumerate()
    {
        harness
            .store
            .append_message(NewMessage {
                id: format!("msg_hist_{idx}"),
                session_id: harness.session.clone(),
                kind: "user".to_owned(),
                data: json!({"time": {"created": now + i64::try_from(idx).unwrap_or(0)}, "text": text}),
                time_created: now + i64::try_from(idx).unwrap_or(0),
            })
            .await
            .expect("seed history");
    }

    let id = MessageId::new().into_inner();
    harness
        .store
        .enqueue(NewInbox {
            id,
            session_id: harness.session.clone(),
            kind: "compaction".to_owned(),
            payload: json!({
                "status": "pending",
                "reason": "manual",
                "level": "full",
                "note": "focus only on db schema"
            }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue full compaction");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["status"], "completed", "{row:?}");
    assert_eq!(row["level"], "full", "{row:?}");
    assert!(
        row.get("keepID").is_none(),
        "level=full clean-slate compaction must omit keepID: {row:?}"
    );

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    let instr = requests[0]
        .messages
        .last()
        .and_then(|m| m.content.iter().find_map(|p| p.as_text()))
        .unwrap_or_default();
    assert!(instr.contains("full (4/4)"), "{instr}");
    assert!(instr.contains("focus only on db schema"), "{instr}");
}

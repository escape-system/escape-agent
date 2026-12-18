//! Terminal-event repair on restart: no duplicate terminal for already-terminal
//! sessions, and normal interruption for busy sessions without messages.

use std::sync::Arc;

use escape_store::{NewEvent, NewMessage};
use serde_json::json;

use super::helpers::terminals;
use crate::support::*;

#[tokio::test]
async fn recovery_does_not_add_a_terminal_to_an_already_terminal_session() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_event(NewEvent {
            id: "evt_recovery_succeeded".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: "session.execution.succeeded".to_owned(),
            data: json!({ "sessionID": harness.session }),
            durable: true,
            version: 1,
            created: now,
        })
        .await
        .expect("terminal event");
    // The crashed process left a step without its completion stamp, so
    // recovery has to repair the row.
    harness
        .store
        .append_message(NewMessage {
            id: "msg_unfinished".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{"type": "text", "text": "half an answer"}]
            }),
            time_created: now,
        })
        .await
        .expect("unfinished assistant");
    // Control: a second session with no prior terminal must keep the normal
    // `interrupted` recovery terminal.
    create_unrelated_root(&harness, "ses_never_terminal").await;
    harness
        .store
        .append_message(NewMessage {
            id: "msg_never_finished".to_owned(),
            session_id: "ses_never_terminal".to_owned(),
            kind: "assistant".to_owned(),
            data: json!({
                "time": {"created": now},
                "agent": "engineer",
                "model": {"providerID": "test", "id": "alpha"},
                "content": [{"type": "text", "text": "unfinished"}]
            }),
            time_created: now,
        })
        .await
        .expect("control assistant");

    let runtime = harness.restart();
    runtime.start().await.expect("start");

    let repaired = harness
        .store
        .get_message(&harness.session, "msg_unfinished")
        .await
        .expect("read repaired")
        .expect("repaired row");
    assert!(repaired["time"]["completed"].is_i64());
    assert_eq!(repaired["finish"], "error");

    let terminal = terminals(&harness.store, &harness.session).await;
    assert_eq!(
        terminal,
        vec!["session.execution.succeeded".to_owned()],
        "recovery must not add a terminal to an already-terminal session"
    );
    assert_eq!(
        terminals(&harness.store, "ses_never_terminal").await,
        vec!["session.execution.interrupted".to_owned()],
        "a session with no terminal is still interrupted exactly once"
    );
}

#[tokio::test]
async fn crash_recovery_marks_busy_session_with_no_messages_idle() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_event(NewEvent {
            id: "evt_started_only".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: "session.execution.started".to_owned(),
            data: json!({ "sessionID": harness.session }),
            durable: true,
            version: 1,
            created: now,
        })
        .await
        .expect("started");
    harness
        .store
        .mark_session_busy(&harness.session, now)
        .await
        .expect("busy");

    let runtime = harness.restart();
    runtime.start().await.expect("start");

    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("read session")
        .expect("session exists");
    assert_eq!(session["outcome"], "interrupted");
    assert!(session["time"]["idle"].is_i64());
    assert_eq!(
        terminals(&harness.store, &harness.session).await,
        vec!["session.execution.interrupted".to_owned()]
    );
}

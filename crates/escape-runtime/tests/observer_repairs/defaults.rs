//! Direct-injection tests for the default-resolution repair commands: `repost`
//! (last user prompt), `restart_subagent` (replay the child prompt) and
//! `switch_model` (`observer.escalation_model` fallback).

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_runtime::RepairCommand;
use serde_json::{Value, json};

use crate::receipts::{assert_refused, repair_verdict};
use crate::support::{
    HangingModel, Harness, OTHER, ROOT, append_user, create_child, create_root, enqueue_user,
    observer_rows, observer_target, observer_text, wait_for_model, wait_for_observer_text,
    wait_until_running,
};

#[tokio::test]
async fn repost_without_text_replays_the_latest_user_prompt() {
    let harness = Harness::new(json!({})).await;
    append_user(&harness, ROOT, "msg_repair_first", "first prompt").await;
    append_user(&harness, ROOT, "msg_repair_last", "latest prompt").await;

    harness.send(RepairCommand::Repost {
        session_id: ROOT.to_owned(),
        text: String::new(),
        reply: None,
    });

    let row = wait_for_observer_text(&harness.store, ROOT, "latest prompt").await;
    assert_eq!(observer_target(&row), Some(ROOT));
}

#[tokio::test]
async fn repost_does_not_duplicate_pending_input() {
    let harness = Harness::new(json!({})).await;
    append_user(&harness, ROOT, "msg_repair_pending", "latest prompt").await;
    enqueue_user(&harness, ROOT, "already waiting").await;
    create_root(&harness.store, ".", OTHER).await;

    harness.send(RepairCommand::Repost {
        session_id: ROOT.to_owned(),
        text: String::new(),
        reply: None,
    });
    // A later explicit switch on another session is the barrier that proves
    // the repost command was processed.
    harness.send(RepairCommand::SwitchModel {
        session_id: OTHER.to_owned(),
        model: "test/beta".to_owned(),
        reply: None,
    });
    wait_for_model(&harness.store, OTHER, "beta").await;

    assert!(
        observer_rows(&harness.store, ROOT)
            .await
            .iter()
            .all(|row| observer_text(row).is_none()),
        "a pending deliverable row must suppress the repost"
    );
}

#[tokio::test]
async fn repost_is_skipped_while_a_turn_is_running() {
    let harness = Harness::with_model(json!({}), Arc::new(HangingModel)).await;
    create_root(&harness.store, ".", OTHER).await;
    append_user(&harness, ROOT, "msg_repair_running", "latest prompt").await;
    enqueue_user(&harness, ROOT, "start").await;
    harness.runtime.notify(ROOT).await.expect("notify");
    wait_until_running(&harness.runtime, ROOT).await;

    harness.send(RepairCommand::Repost {
        session_id: ROOT.to_owned(),
        text: String::new(),
        reply: None,
    });
    // The running prompt is no longer in the inbox, so only the idle check can
    // stop a duplicate execution.
    harness.send(RepairCommand::SwitchModel {
        session_id: OTHER.to_owned(),
        model: "test/beta".to_owned(),
        reply: None,
    });
    wait_for_model(&harness.store, OTHER, "beta").await;

    assert!(
        observer_rows(&harness.store, ROOT)
            .await
            .iter()
            .all(|row| observer_text(row).is_none()),
        "a running turn must suppress the repost"
    );

    harness.runtime.interrupt(ROOT).await.expect("interrupt");
}

#[tokio::test]
async fn switch_model_rejects_a_model_outside_the_catalog() {
    let harness = Harness::new(json!({})).await;
    create_root(&harness.store, ".", OTHER).await;

    harness.send(RepairCommand::SwitchModel {
        session_id: ROOT.to_owned(),
        model: "test/ghost".to_owned(),
        reply: None,
    });
    // A valid switch on another session is the barrier that proves the ghost
    // command was processed before we read ROOT.
    harness.send(RepairCommand::SwitchModel {
        session_id: OTHER.to_owned(),
        model: "test/beta".to_owned(),
        reply: None,
    });
    wait_for_model(&harness.store, OTHER, "beta").await;

    let row = harness
        .store
        .get_session(ROOT)
        .await
        .expect("session")
        .expect("root");
    assert_eq!(
        row["model"]["id"], "alpha",
        "a model missing from the catalog must not be persisted"
    );
}

#[tokio::test]
async fn restart_subagent_replays_the_child_prompt_with_the_note() {
    let harness = Harness::new(json!({})).await;
    let child = create_child(&harness, ROOT, "ses_observer_child", ".").await;
    append_user(&harness, &child, "msg_child_prompt", "please fix the build").await;

    // Destructive repairs require a prior non-destructive ladder attempt.
    harness.send(RepairCommand::Checkpoint {
        session_id: child.clone(),
        reply: None,
    });
    harness.send(RepairCommand::RestartSubagent {
        session_id: child.clone(),
        note: "the child stalled".to_owned(),
        reply: None,
    });

    let expected = "please fix the build\n\n[observer restart] the child stalled";
    let row = wait_for_observer_text(&harness.store, &child, expected).await;
    assert_eq!(observer_target(&row), Some(ROOT));
}

#[tokio::test]
async fn restart_subagent_never_restarts_the_root_session() {
    let harness = Harness::with_receipts(json!({})).await;
    append_user(&harness, ROOT, "msg_root_prompt", "root task").await;

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::RestartSubagent,
            json!({"note": "stalled"}),
        ))
        .await
        .expect("root refusal is a verdict");
    assert_refused(&outcome, "root session");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("root session")),
        "refusal must name the root-session restriction: {outcome:?}"
    );
    let pending = harness.store.list_inbox(ROOT).await.expect("inbox");
    assert!(
        pending
            .iter()
            .all(|item| item.get("type").and_then(Value::as_str) != Some("synthetic")),
        "the root must not receive an observer replay: {pending:?}"
    );
}

#[tokio::test]
async fn switch_model_without_a_model_uses_the_escalation_model() {
    let harness = Harness::new(json!({
        "observer": {"escalation_model": "test/beta"}
    }))
    .await;

    harness.send(RepairCommand::SwitchModel {
        session_id: ROOT.to_owned(),
        model: String::new(),
        reply: None,
    });

    wait_for_model(&harness.store, ROOT, "beta").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.sink.count("session.model.selected") == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session.model.selected"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let events = harness.sink.data("session.model.selected");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["sessionID"], ROOT);
    assert_eq!(events[0]["model"]["id"], "beta");
}

#[tokio::test]
async fn switch_model_without_any_configured_model_changes_nothing() {
    let harness = Harness::new(json!({})).await;
    create_root(&harness.store, ".", OTHER).await;

    harness.send(RepairCommand::SwitchModel {
        session_id: ROOT.to_owned(),
        model: String::new(),
        reply: None,
    });
    // Barrier: an explicit switch on another session is applied after the
    // fallback failed on the first one.
    harness.send(RepairCommand::SwitchModel {
        session_id: OTHER.to_owned(),
        model: "test/beta".to_owned(),
        reply: None,
    });
    wait_for_model(&harness.store, OTHER, "beta").await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.sink.count("session.model.selected") == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for session.model.selected"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let root = harness
        .store
        .get_session(ROOT)
        .await
        .expect("session")
        .expect("exists");
    assert_eq!(root["model"]["id"], "alpha");
    let events = harness.sink.data("session.model.selected");
    assert_eq!(events.len(), 1, "only the explicit switch emitted an event");
    assert_eq!(events[0]["sessionID"], OTHER);
}

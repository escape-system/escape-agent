//! `roster(wait_all = true)` barrier semantics across child completions, peer
//! notes, and unrelated sibling activity.

use std::sync::Arc;
use std::time::Duration;

use escape_runtime::SubagentTools;
use serde_json::json;

use super::super::session_messages;
use crate::support::*;

struct GatedPairModel {
    gate1: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    gate2: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    step: std::sync::atomic::AtomicUsize,
}

impl escape_runtime::ModelClient for GatedPairModel {
    fn stream(
        &self,
        request: escape_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<escape_llm::LlmStream, escape_llm::LlmError>>
    {
        use escape_llm::{LlmEvent, Usage};
        use futures_util::StreamExt;
        use futures_util::stream;
        use std::sync::atomic::Ordering;

        let idx = self.step.fetch_add(1, Ordering::SeqCst);
        let gate = if request_contains(&request, "work 2")
            || (!request_contains(&request, "work 1") && idx != 0)
        {
            self.gate2.lock().expect("gate2").take()
        } else {
            self.gate1.lock().expect("gate1").take()
        };
        Box::pin(async move {
            if let Some(rx) = gate {
                let _ = rx.await;
            }
            let reply = format!("done-{idx}");
            Ok(stream::iter(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: reply.clone(),
                },
                LlmEvent::TextEnd { text: reply },
                LlmEvent::Finish {
                    reason: "stop".to_owned(),
                    usage: Usage::default(),
                },
            ])
            .boxed())
        })
    }
}

#[tokio::test]
async fn roster_wait_all_suppresses_early_wakes_until_all_children_settle() {
    use escape_runtime::Runtime;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    let (gate1_tx, gate1_rx) = tokio::sync::oneshot::channel();
    let (gate2_tx, gate2_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let model = Arc::new(GatedPairModel {
        gate1: Mutex::new(Some(gate1_rx)),
        gate2: Mutex::new(Some(gate2_rx)),
        step: AtomicUsize::new(0),
    });
    let runtime = Runtime::new_with_model_client(harness.config.clone(), model);
    let registry = SubagentTools::new(runtime).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let roster = registry.get("roster").cloned().expect("roster");

    let mut ids = Vec::new();
    for i in 1..=2 {
        let out = spawn
            .execute(
                &tool_context(&harness, &harness.session),
                json!({
                    "description": format!("worker {i}"),
                    "prompt": format!("work {i}"),
                    "background": true,
                }),
            )
            .await
            .expect("spawn bg");
        ids.push(
            out.metadata.expect("meta")["sessionID"]
                .as_str()
                .expect("id")
                .to_owned(),
        );
    }

    let ctx = tool_context(&harness, &harness.session);
    let wait_task = tokio::spawn(async move {
        roster
            .execute(
                &ctx,
                json!({ "wait_seconds": 10, "wait_all": true, "session_ids": ids }),
            )
            .await
    });

    // Finish child 1, ensure wait_all stays waiting while child 2 is still busy.
    let _ = gate1_tx.send(());
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !wait_task.is_finished(),
        "wait_all must not wake early when only the first child settles"
    );

    // Finish child 2: wait_all returns with wakeReason = all_settled and both settledIDs.
    let _ = gate2_tx.send(());
    let result = tokio::time::timeout(IDLE_WAIT, wait_task)
        .await
        .expect("roster finished")
        .expect("join")
        .expect("roster ok");
    let meta = result.metadata.expect("meta");
    assert_eq!(meta["wakeReason"], "all_settled");
    assert_eq!(meta["settledIDs"].as_array().expect("settled").len(), 2);
}

#[tokio::test]
async fn roster_wait_all_suppresses_peer_notes_and_unrelated_sibling_completions() {
    use escape_runtime::Runtime;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    let (gate1_tx, gate1_rx) = tokio::sync::oneshot::channel();
    let (gate2_tx, gate2_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let model = Arc::new(GatedPairModel {
        gate1: Mutex::new(Some(gate1_rx)),
        gate2: Mutex::new(Some(gate2_rx)),
        step: AtomicUsize::new(0),
    });
    let runtime = Runtime::new_with_model_client(harness.config.clone(), model);
    let registry = SubagentTools::new(runtime).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let roster = registry.get("roster").cloned().expect("roster");
    let talk = registry.get("talk").cloned().expect("talk");

    let mut ids = Vec::new();
    for i in 1..=2 {
        let out = spawn
            .execute(
                &tool_context(&harness, &harness.session),
                json!({
                    "description": format!("worker {i}"),
                    "prompt": format!("work {i}"),
                    "background": true,
                }),
            )
            .await
            .expect("spawn bg");
        ids.push(
            out.metadata.expect("meta")["sessionID"]
                .as_str()
                .expect("id")
                .to_owned(),
        );
    }

    let watched_id = ids[0].clone();
    let other_id = ids[1].clone();
    let ctx = tool_context(&harness, &harness.session);
    let wait_task = tokio::spawn(async move {
        roster
            .execute(
                &ctx,
                json!({ "wait_seconds": 30, "wait_all": true, "session_ids": [watched_id] }),
            )
            .await
    });

    // Routine `talk(kind="note")` from watched child must not break wait_all.
    talk.execute(
        &tool_context(&harness, &ids[0]),
        json!({ "to": harness.session, "kind": "note", "text": "still working" }),
    )
    .await
    .expect("talk note");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !wait_task.is_finished(),
        "wait_all must suppress routine peer note from watched child"
    );

    // Unrelated active sibling (`other_id`) completing must not break wait_all for `[watched_id]`.
    let _ = gate2_tx.send(());
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut settled_other = false;
    while tokio::time::Instant::now() < deadline {
        if harness
            .store
            .session_node(&other_id)
            .await
            .expect("node")
            .is_some_and(|n| n.status != "busy")
        {
            settled_other = true;
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    assert!(settled_other, "unrelated sibling settled");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !wait_task.is_finished(),
        "wait_all must not wake early on unrelated active child's completion"
    );

    // Finish watched child: wait_all settles cleanly with `all_settled`.
    let _ = gate1_tx.send(());
    let result = tokio::time::timeout(IDLE_WAIT, wait_task)
        .await
        .expect("roster finished")
        .expect("join")
        .expect("roster ok");
    let meta = result.metadata.expect("meta");
    assert_eq!(meta["wakeReason"], "all_settled");
}

#[tokio::test]
async fn roster_wait_all_ignores_first_child_subagent_inbox_until_second_settles() {
    use escape_runtime::Runtime;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    let (gate1_tx, gate1_rx) = tokio::sync::oneshot::channel();
    let (gate2_tx, gate2_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    let model = Arc::new(GatedPairModel {
        gate1: Mutex::new(Some(gate1_rx)),
        gate2: Mutex::new(Some(gate2_rx)),
        step: AtomicUsize::new(0),
    });
    let runtime = Runtime::new_with_model_client(harness.config.clone(), model);
    let registry = SubagentTools::new(runtime).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let roster = registry.get("roster").cloned().expect("roster");

    let mut ids = Vec::new();
    for i in 1..=2 {
        let out = spawn
            .execute(
                &tool_context(&harness, &harness.session),
                json!({
                    "description": format!("pair worker {i}"),
                    "prompt": format!("work {i}"),
                    "background": true,
                }),
            )
            .await
            .expect("spawn bg");
        ids.push(
            out.metadata.expect("meta")["sessionID"]
                .as_str()
                .expect("id")
                .to_owned(),
        );
    }

    let ctx = tool_context(&harness, &harness.session);
    let wait_ids = ids.clone();
    let wait_task = tokio::spawn(async move {
        roster
            .execute(
                &ctx,
                json!({ "wait_seconds": 30, "wait_all": true, "session_ids": wait_ids }),
            )
            .await
    });

    // Release worker 1 and wait until its watcher actually delivers the
    // `source: "subagent"` synthetic completion message to caller's inbox/transcript.
    let _ = gate1_tx.send(());
    let deadline = tokio::time::Instant::now() + EVENT_WAIT;
    let mut delivered_w1 = false;
    while tokio::time::Instant::now() < deadline {
        let messages = session_messages(&harness.store, &harness.session).await;
        if messages.iter().any(|msg| {
            msg["type"] == "synthetic"
                && msg["metadata"]["source"] == "subagent"
                && msg["metadata"]["childID"] == ids[0].as_str()
        }) {
            delivered_w1 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(delivered_w1, "worker 1 subagent completion delivered");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !wait_task.is_finished(),
        "wait_all must NOT wake on worker 1's subagent inbox completion while worker 2 is still running"
    );

    let _ = gate2_tx.send(());
    let result = tokio::time::timeout(IDLE_WAIT, wait_task)
        .await
        .expect("roster finished")
        .expect("join")
        .expect("roster ok");
    let meta = result.metadata.expect("meta");
    assert_eq!(meta["wakeReason"], "all_settled");
    assert_eq!(meta["settledIDs"].as_array().expect("settled").len(), 2);
}

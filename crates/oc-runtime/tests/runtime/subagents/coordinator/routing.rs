//! Organizer upper-session worker attachment, reporting routes, and `builder` permissions.

use std::sync::Arc;
use std::time::Duration;

use oc_runtime::SubagentTools;
use serde_json::{Value, json};

use super::super::session_messages;
use crate::support::*;

struct SingleGateModel {
    gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl oc_runtime::ModelClient for SingleGateModel {
    fn stream(
        &self,
        request: oc_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<oc_llm::LlmStream, oc_llm::LlmError>> {
        use futures_util::StreamExt;
        use futures_util::stream;
        use oc_llm::{LlmEvent, Usage};
        let is_worker = request.messages.iter().any(|msg| {
            msg.content.iter().any(|part| {
                part.as_text()
                    .is_some_and(|text| text.contains("check crate"))
            })
        });
        let gate = if is_worker {
            self.gate.lock().expect("gate").take()
        } else {
            None
        };
        Box::pin(async move {
            if let Some(rx) = gate {
                let _ = rx.await;
            }
            let text = "worker finished cleanly".to_owned();
            Ok(stream::iter(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: text.clone(),
                },
                LlmEvent::TextEnd { text },
                LlmEvent::Finish {
                    reason: "stop".to_owned(),
                    usage: Usage::default(),
                },
            ])
            .boxed())
        })
    }
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn organizer_attaches_workers_to_upper_session_and_routes_reporting() {
    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({
            "subagents": {
                "background_default": true,
                "digest_model": "test/alpha"
            }
        }),
        None,
    )
    .await;
    // Switch root to /basic (`max_depth = 1`) to prove coordinator parent-attachment
    // works even when depth-2 nesting is prohibited.
    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                metadata: Some(json!({"subagentMode": "basic"})),
                ..oc_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch basic mode");

    let model = Arc::new(SingleGateModel {
        gate: std::sync::Mutex::new(Some(gate_rx)),
    });
    let runtime = oc_runtime::Runtime::new_with_model_client(harness.config.clone(), model)
        .with_scribe(FakeScribe::new("checked cleanly"));
    let registry = SubagentTools::new(runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let roster = registry.get("roster").cloned().expect("roster");
    let digest = registry.get("digest").expect("digest");
    let talk = registry.get("talk").expect("talk");

    // 1. Root spawns persistent organizer coordinator.
    let org_res = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "team leader",
                "prompt": "lead workers",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_res.metadata.expect("org meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle");
    let org_node = harness
        .store
        .session_node(&org_id)
        .await
        .expect("org node")
        .expect("present");
    assert_eq!(org_node.parent_id, None, "organizer sits at root level");
    assert_eq!(org_node.depth, 0);
    assert_eq!(org_node.root_id, harness.session);
    assert_eq!(org_node.peer_id.as_deref(), Some(harness.session.as_str()));
    let org_info = harness
        .store
        .get_session(&org_id)
        .await
        .expect("org info")
        .expect("present");
    assert!(org_info.get("parentID").is_none());
    assert_eq!(org_info["metadata"]["peerID"], harness.session);

    let root_roster = roster
        .execute(&tool_context(&harness, &harness.session), json!({}))
        .await
        .expect("root roster");
    let root_children = root_roster.metadata.expect("root roster meta")["children"]
        .as_array()
        .expect("children")
        .clone();
    let org_entry = root_children
        .iter()
        .find(|entry| entry["id"] == org_id)
        .expect("root roster lists peer organizer");
    assert!(org_entry.get("parentID").is_none());
    assert_eq!(org_entry["peerID"], harness.session);
    assert_eq!(org_entry["depth"], 0);

    // 2. Organizer spawns a worker: automatically attaches onto the main session
    // (`depth = 1`) even under `/basic`, carrying `coordinatorID = org_id`.
    let worker_res = spawn
        .execute(
            &tool_context(&harness, &org_id),
            json!({
                "agent": "builder",
                "description": "run cargo check",
                "prompt": "check crate",
                "background": true,
            }),
        )
        .await
        .expect("organizer spawns builder onto parent session");
    let worker_id = worker_res.metadata.expect("worker meta")["sessionID"]
        .as_str()
        .expect("worker id")
        .to_owned();
    let worker_node = harness
        .store
        .session_node(&worker_id)
        .await
        .expect("node")
        .expect("present");
    assert_eq!(
        worker_node.parent_id.as_deref(),
        Some(harness.session.as_str()),
        "worker sits directly under the upper root session"
    );
    assert_eq!(worker_node.depth, 1);
    let worker_info = harness
        .store
        .get_session(&worker_id)
        .await
        .expect("info")
        .expect("present");
    assert_eq!(worker_info["metadata"]["coordinatorID"], org_id);

    // Non-coordinator worker cannot attach siblings to its parent session or as peers.
    let worker_err = spawn
        .execute(
            &tool_context(&harness, &worker_id),
            json!({
                "agent": "explore",
                "description": "illegal",
                "prompt": "nope",
                "spawn": { "attach": "parent" }
            }),
        )
        .await
        .expect_err("non-coordinator cannot attach to parent");
    assert!(
        worker_err.to_string().contains("SpawnForbiddenError"),
        "{worker_err}"
    );
    let peer_err = spawn
        .execute(
            &tool_context(&harness, &worker_id),
            json!({
                "agent": "explore",
                "description": "illegal peer",
                "prompt": "nope",
                "spawn": { "attach": "peer" }
            }),
        )
        .await
        .expect_err("non-coordinator child cannot attach as peer");
    assert!(
        peer_err.to_string().contains("SpawnForbiddenError"),
        "{peer_err}"
    );

    // 3. Coordinated worker talks upward: omitted `to` routes to organizer, while
    // explicit `to = root` is rejected while coordinator is active.
    talk.execute(
        &tool_context(&harness, &worker_id),
        json!({"kind": "note", "text": "progress to leader"}),
    )
    .await
    .expect("default talk routes to coordinator");
    let org_inbox = harness.store.list_inbox(&org_id).await.expect("org inbox");
    let org_msgs_after_talk = session_messages(&harness.store, &org_id).await;
    assert!(
        org_inbox
            .iter()
            .any(|row| row.pointer("/payload/text").and_then(Value::as_str)
                == Some("progress to leader"))
            || org_msgs_after_talk.iter().any(|msg| {
                msg.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains("progress to leader"))
            }),
        "omitted `to` on coordinated worker delivered to organizer: inbox={org_inbox:?} msgs={org_msgs_after_talk:?}"
    );
    let direct_root_err = talk
        .execute(
            &tool_context(&harness, &worker_id),
            json!({"to": harness.session, "kind": "note", "text": "bypass leader"}),
        )
        .await
        .expect_err("coordinated worker cannot bypass active coordinator to root");
    assert!(
        direct_root_err.to_string().contains(&org_id),
        "error names coordinator: {direct_root_err}"
    );

    // Drain organizer inbox before testing `roster(wait_all=true)` across coordinated siblings.
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle after talk");
    let ctx_org = tool_context(&harness, &org_id);
    let wait_task = tokio::spawn(async move {
        roster
            .execute(&ctx_org, json!({"wait_seconds": 10, "wait_all": true}))
            .await
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !wait_task.is_finished(),
        "organizer roster must watch busy coordinated siblings on parent session"
    );
    let _ = gate_tx.send(());
    let roster_out = tokio::time::timeout(IDLE_WAIT, wait_task)
        .await
        .expect("roster finished")
        .expect("join")
        .expect("roster ok");
    let roster_meta = roster_out.metadata.expect("roster meta");
    assert_eq!(roster_meta["wakeReason"], "all_settled");
    assert_eq!(roster_meta["counts"]["total"], 1);
    assert_eq!(roster_meta["counts"]["completed"], 1);
    assert_eq!(roster_meta["siblings"][0]["coordinatorID"], org_id);

    // 4. Completion synthetic landed on organizer, NOT root.
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org settled");
    let org_msgs = session_messages(&harness.store, &org_id).await;
    assert!(
        org_msgs.iter().any(|m| {
            m.get("type").and_then(Value::as_str) == Some("synthetic")
                && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(&worker_id)
        }),
        "organizer received completion report for sibling worker"
    );
    let root_msgs = session_messages(&harness.store, &harness.session).await;
    assert!(
        !root_msgs.iter().any(|m| {
            m.pointer("/metadata/childID").and_then(Value::as_str) == Some(&worker_id)
        }),
        "root session was NOT spammed with worker completion"
    );

    // 5. Organizer may summarize coordinated sibling via `digest`, report
    // back to its main peer via `talk` (omitted `to`), and root can `digest`
    // and continue the peer organizer across waves.
    let digest_res = digest
        .execute(
            &tool_context(&harness, &org_id),
            json!({"session_id": worker_id, "question": "status?"}),
        )
        .await
        .expect("coordinator can digest coordinated sibling");
    assert!(!digest_res.output.unwrap_or_default().is_empty());

    talk.execute(
        &tool_context(&harness, &org_id),
        json!({"kind": "note", "text": "synthesis ready"}),
    )
    .await
    .expect("peer organizer talks back to main session");
    let root_inbox = harness
        .store
        .list_inbox(&harness.session)
        .await
        .expect("root inbox");
    let root_msgs_after_talk = session_messages(&harness.store, &harness.session).await;
    assert!(
        root_inbox.iter().any(|row| {
            row.pointer("/payload/text").and_then(Value::as_str) == Some("synthesis ready")
        }) || root_msgs_after_talk.iter().any(|msg| {
            msg.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains("synthesis ready"))
        }),
        "organizer talk delivered to main session: inbox={root_inbox:?} msgs={root_msgs_after_talk:?}"
    );

    let root_digest_org = digest
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"session_id": org_id, "question": "what did organizer report?"}),
        )
        .await
        .expect("main session can digest peer organizer");
    assert!(!root_digest_org.output.unwrap_or_default().is_empty());

    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "sessionID": org_id,
                "description": "next wave",
                "prompt": "continue coordination",
                "background": true,
            }),
        )
        .await
        .expect("main session can continue peer organizer");
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle wave 2");

    // 6. Verify organizer & builder permission matrices through ConfigService.
    for action in ["shell", "bash", "edit", "write", "patch"] {
        assert_eq!(
            harness
                .config
                .config
                .evaluate(Some("organizer"), action, "*"),
            oc_config::Effect::Deny,
            "organizer must deny {action}"
        );
    }
    for action in ["read", "glob", "grep", "code_intel"] {
        assert_eq!(
            harness
                .config
                .config
                .evaluate(Some("organizer"), action, "*"),
            oc_config::Effect::Allow,
            "organizer keeps read-only {action}"
        );
    }
    for action in ["edit", "write", "patch", "question"] {
        assert_eq!(
            harness.config.config.evaluate(Some("builder"), action, "*"),
            oc_config::Effect::Deny,
            "builder->foreman must deny {action}"
        );
    }
    for action in ["shell", "job", "read", "subagent"] {
        assert_eq!(
            harness.config.config.evaluate(Some("builder"), action, "*"),
            oc_config::Effect::Allow,
            "builder->foreman must allow {action}"
        );
    }

    // 7. Deleting the main session cascades to its peer organizer too.
    harness
        .store
        .delete_session(&harness.session)
        .await
        .expect("delete root");
    assert!(
        harness
            .store
            .get_session(&org_id)
            .await
            .expect("get org")
            .is_none(),
        "deleting root deletes its peer organizer"
    );
}

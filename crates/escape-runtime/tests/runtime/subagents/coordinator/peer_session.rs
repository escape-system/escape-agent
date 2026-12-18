//! Peer organizer interrupt propagation, tool argument fallbacks, and project-box isolation.

use std::sync::Arc;
use std::time::Duration;

use escape_runtime::SubagentTools;
use serde_json::json;

use super::helpers::enable_l4;
use crate::support::*;

#[tokio::test]
async fn parent_interrupt_also_interrupts_peer_coordinator_session() {
    use escape_llm::LlmEvent;
    use futures_util::StreamExt;
    use futures_util::stream;
    use std::sync::Mutex;

    struct BlockingCoordinatorModel {
        started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl escape_runtime::ModelClient for BlockingCoordinatorModel {
        fn stream(
            &self,
            _request: escape_llm::LlmRequest,
        ) -> futures_util::future::BoxFuture<
            'static,
            Result<escape_llm::LlmStream, escape_llm::LlmError>,
        > {
            let tx = self.started.lock().expect("started").take();
            Box::pin(async move {
                if let Some(tx) = tx {
                    let _ = tx.send(());
                }
                let s = stream::once(async { LlmEvent::StepStart })
                    .chain(stream::pending())
                    .boxed();
                Ok(s)
            })
        }
    }

    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let model = Arc::new(BlockingCoordinatorModel {
        started: Mutex::new(Some(started_tx)),
    });
    let runtime = escape_runtime::Runtime::new_with_model_client(harness.config.clone(), model);
    runtime.start().await.expect("start");

    let registry = SubagentTools::new(runtime.clone()).registry();
    let spawn = registry.get("subagent").expect("subagent");
    let out = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "role": "coordinator",
                "description": "peer coordinator",
                "prompt": "stay running until parent interrupted",
                "background": true,
            }),
        )
        .await
        .expect("spawn peer organizer");
    let org_id = out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();

    tokio::time::timeout(Duration::from_secs(5), started_rx)
        .await
        .expect("coordinator started streaming")
        .expect("oneshot ok");

    runtime
        .interrupt_with_reason(&harness.session, escape_types::InterruptReason::User)
        .await
        .expect("interrupt root");
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("peer coordinator settled after parent interrupt");
}

#[tokio::test]
async fn subagent_accepts_omitted_description_with_fallback() {
    let harness = Harness::new(
        vec![
            text_script("first ok"),
            text_script("root ok 1"),
            text_script("continued ok"),
            text_script("root ok 2"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let spawn = subagent_tool(&harness, "subagent");

    let created = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "prompt": "Inspect codebase structure cleanly",
                "background": true,
            }),
        )
        .await
        .expect("subagent without description succeeds");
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
        .expect("root idle after first wave");

    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "sessionID": org_id,
                "prompt": "Second verification pass",
                "background": true,
            }),
        )
        .await
        .expect("subagent continuation without description succeeds");
    harness
        .wait_for_events("session.execution.succeeded", 4)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle after second wave");
}

#[tokio::test]
async fn depth_zero_peer_organizer_does_not_receive_project_boxes() {
    let harness = Harness::new(
        vec![
            text_script("organizer peer turn ok"),
            text_script("root received peer result"),
        ],
        Arc::new(AllowAll),
        json!({
            "project_boxes": { "enabled": true },
            "subagents": { "background_default": true }
        }),
        None,
    )
    .await;
    enable_l4(&harness).await;
    let project_id = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("root session")
        .and_then(|s| s["projectID"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "prj_runtime_test".to_owned());
    harness
        .store
        .write_box_scoped(
            escape_store::WriteBox {
                project_id: Some(project_id),
                scope: Some("project".to_owned()),
                key: "architecture-note".to_owned(),
                description: Some("Shared invariant".to_owned()),
                content: "important".to_owned(),
                ..escape_store::WriteBox::default()
            },
            false,
        )
        .await
        .expect("seed project box");

    let spawn = subagent_tool(&harness, "subagent");
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "peer organizer check",
                "prompt": "Report status",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    harness
        .wait_for_events("session.execution.succeeded", 2)
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let reqs = harness.model.requests();
    assert!(!reqs.is_empty());
    let org_system = reqs[0].system.join("\n");
    assert!(
        !org_system.contains("architecture-note"),
        "peer organizer must not receive root oc/project-boxes: {org_system}"
    );
}

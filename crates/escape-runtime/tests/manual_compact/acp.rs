//! Antigravity ACP compaction routed through the harness turn hook, clearing
//! the stored ACP session id after the summary completes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_store::NewMessage;
use serde_json::json;

use crate::support::*;

struct MockAcpHarness {
    requests: Mutex<Vec<escape_runtime::HarnessTurnRequest>>,
}

#[async_trait::async_trait]
impl escape_runtime::HarnessTurnHook for MockAcpHarness {
    fn handles(&self, model: &escape_types::ModelRef) -> bool {
        model.provider_id == "antigravity-acp"
    }

    fn resolve_model(
        &self,
        catalog: &Catalog,
        _reference: &str,
    ) -> Option<escape_llm::ResolvedModel> {
        let client = SharedLlmClient::new(LlmClient::new().expect("client"));
        let mut resolved = client.resolve_model(catalog, "test/alpha").ok()?;
        resolved.model.provider_id = escape_llm::SharedStr::intern("antigravity-acp");
        resolved.model.id = escape_llm::SharedStr::intern("gemini-2.5-pro");
        "antigravity-acp".clone_into(&mut resolved.provider.id);
        Some(resolved)
    }

    async fn run_turn(
        &self,
        request: escape_runtime::HarnessTurnRequest,
        _cancel: escape_runtime::HarnessCancelToken,
        events: tokio::sync::mpsc::UnboundedSender<escape_runtime::HarnessStreamEvent>,
    ) -> escape_runtime::HarnessTurnOutcome {
        self.requests.lock().expect("requests").push(request);
        let _ = events.send(escape_runtime::HarnessStreamEvent::TextDelta(
            "## Objective\nACP compacted summary".to_owned(),
        ));
        let _ = events.send(escape_runtime::HarnessStreamEvent::TextEnd(String::new()));
        escape_runtime::HarnessTurnOutcome {
            acp_session_id: Some("acp_summary_ephemeral".to_owned()),
            interrupted: false,
            finish: escape_types::message::FinishReason::Stop,
            raw_finish: None,
            error: None,
            input_tokens: 120,
            output_tokens: 30,
            reasoning_tokens: 0,
            cache_read_tokens: 0,
            cost: 0.0,
        }
    }
}

#[tokio::test]
async fn antigravity_acp_compaction_uses_harness_hook_and_clears_acp_session_id() {
    let harness = Harness::new(vec![]).await;
    let hook = Arc::new(MockAcpHarness {
        requests: Mutex::new(Vec::new()),
    });
    harness
        .runtime
        .set_harness_turn_hook(Arc::clone(&hook) as _);

    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                model: Some(json!({"providerID": "antigravity-acp", "id": "gemini-2.5-pro"})),
                metadata: Some(json!({"acpSessionID": "acp_pre_compaction", "keepFlag": true})),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch acp session");

    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_acp_u1".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"time": {"created": now}, "text": "summarize my prior ACP work"}),
            time_created: now,
        })
        .await
        .expect("user message");

    harness.enqueue_compaction_steered().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["status"], "completed", "{rows:?}");
    assert_eq!(rows[0]["summary"], "## Objective\nACP compacted summary");

    let recorded = hook.requests.lock().expect("requests").clone();
    assert_eq!(recorded.len(), 1, "expected single harness compaction turn");
    assert_eq!(
        recorded[0].acp_session_id.as_deref(),
        Some("acp_pre_compaction")
    );
    assert_eq!(
        recorded[0].policy_signature,
        escape_types::COMPACTION_POLICY_SEGMENT
    );
    assert!(!recorded[0].permission_auto_allow);
    assert!(recorded[0].transcript_summary.is_some());

    let stored = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("read session")
        .expect("session row");
    assert_eq!(stored["metadata"]["keepFlag"], true);
    assert!(
        stored["metadata"].get("acpSessionID").is_none(),
        "acpSessionID must be cleared so post-compaction turns do not resume stale state: {stored}"
    );
}

#[tokio::test]
async fn cancelled_compaction_harness_task_is_aborted_when_cancel_is_ignored() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::Notify;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct StuckCompactionHarness {
        started: Arc<Notify>,
        dropped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl escape_runtime::HarnessTurnHook for StuckCompactionHarness {
        fn handles(&self, model: &escape_types::ModelRef) -> bool {
            model.provider_id == "antigravity-acp"
        }

        fn resolve_model(
            &self,
            catalog: &Catalog,
            _reference: &str,
        ) -> Option<escape_llm::ResolvedModel> {
            let client = SharedLlmClient::new(LlmClient::new().expect("client"));
            let mut resolved = client.resolve_model(catalog, "test/alpha").ok()?;
            resolved.model.provider_id = escape_llm::SharedStr::intern("antigravity-acp");
            resolved.model.id = escape_llm::SharedStr::intern("gemini-2.5-pro");
            "antigravity-acp".clone_into(&mut resolved.provider.id);
            Some(resolved)
        }

        async fn run_turn(
            &self,
            _request: escape_runtime::HarnessTurnRequest,
            _cancel: escape_runtime::HarnessCancelToken,
            _events: tokio::sync::mpsc::UnboundedSender<escape_runtime::HarnessStreamEvent>,
        ) -> escape_runtime::HarnessTurnOutcome {
            let _guard = DropFlag(Arc::clone(&self.dropped));
            self.started.notify_one();
            std::future::pending::<()>().await;
            unreachable!("stuck hook must be aborted")
        }
    }

    let harness = Harness::new(vec![]).await;
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let hook = Arc::new(StuckCompactionHarness {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
    });
    harness
        .runtime
        .set_harness_turn_hook(Arc::clone(&hook) as _);

    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                model: Some(json!({"providerID": "antigravity-acp", "id": "gemini-2.5-pro"})),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch acp session");

    let now = escape_types::now_millis();
    harness
        .store
        .append_message(NewMessage {
            id: "msg_acp_stuck_u1".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"time": {"created": now}, "text": "summarize my stuck work"}),
            time_created: now,
        })
        .await
        .expect("user message");

    harness.enqueue_compaction_steered().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("stuck compaction hook started");
    harness
        .runtime
        .interrupt(&harness.session)
        .await
        .expect("interrupt stuck compaction");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(15))
        .await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        dropped.load(Ordering::SeqCst),
        "stuck compaction harness task must be aborted so its Drop guard fires"
    );
}

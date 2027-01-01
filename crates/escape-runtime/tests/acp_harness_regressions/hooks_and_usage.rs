use std::sync::{Arc, Mutex};

use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_runtime::{
    HarnessCancelToken, HarnessStreamEvent, HarnessToolStatus, HarnessTurnHook, HarnessTurnOutcome,
    HarnessTurnRequest,
};
use escape_store::SessionPatch;
use escape_types::ModelRef;
use escape_types::message::FinishReason;
use serde_json::{Value, json};

#[allow(dead_code, unused_imports)]
#[path = "../runtime/support.rs"]
mod support;

use support::*;

struct RecordingHook {
    provider: &'static str,
    label: &'static str,
    requests: Mutex<Vec<HarnessTurnRequest>>,
    events: Vec<HarnessStreamEvent>,
    outcome_input: i64,
    outcome_cost: f64,
}

impl RecordingHook {
    fn new(
        provider: &'static str,
        label: &'static str,
        events: Vec<HarnessStreamEvent>,
        outcome_input: i64,
        outcome_cost: f64,
    ) -> Self {
        Self {
            provider,
            label,
            requests: Mutex::new(Vec::new()),
            events,
            outcome_input,
            outcome_cost,
        }
    }
}

#[async_trait::async_trait]
impl HarnessTurnHook for RecordingHook {
    fn handles(&self, model: &ModelRef) -> bool {
        model.provider_id == self.provider
    }

    fn runtime_label(&self) -> &str {
        self.label
    }

    fn resolve_model(
        &self,
        catalog: &Catalog,
        reference: &str,
    ) -> Option<escape_llm::ResolvedModel> {
        let parsed = escape_llm::catalog::parse_reference(reference).ok()?;
        if parsed.provider != self.provider {
            return None;
        }
        let client = SharedLlmClient::new(LlmClient::new().expect("client"));
        let mut resolved = client.resolve_model(catalog, "test/alpha").ok()?;
        resolved.model.provider_id.clone_from(&parsed.provider);
        resolved.model.id = parsed.id;
        resolved.provider.id = parsed.provider;
        Some(resolved)
    }

    async fn run_turn(
        &self,
        request: HarnessTurnRequest,
        _cancel: HarnessCancelToken,
        tx: tokio::sync::mpsc::UnboundedSender<HarnessStreamEvent>,
    ) -> HarnessTurnOutcome {
        self.requests.lock().expect("requests").push(request);
        for event in &self.events {
            let _ = tx.send(event.clone());
        }
        HarnessTurnOutcome {
            acp_session_id: None,
            interrupted: false,
            finish: FinishReason::Stop,
            raw_finish: None,
            error: None,
            input_tokens: self.outcome_input,
            output_tokens: 0,
            reasoning_tokens: 0,
            cache_read_tokens: 0,
            cost: self.outcome_cost,
        }
    }
}

#[tokio::test]
async fn multiple_registered_harness_hooks_coexist_and_route_per_provider() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let claude = Arc::new(RecordingHook::new(
        "claude-acp",
        "Claude ACP",
        vec![
            HarnessStreamEvent::TextDelta("from claude".to_owned()),
            HarnessStreamEvent::TextEnd(String::new()),
        ],
        10,
        0.01,
    ));
    let codex = Arc::new(RecordingHook::new(
        "codex-acp",
        "Codex ACP",
        vec![
            HarnessStreamEvent::TextDelta("from codex".to_owned()),
            HarnessStreamEvent::TextEnd(String::new()),
        ],
        20,
        0.02,
    ));

    let runtime = harness.restart();
    runtime.register_harness_turn_hook(Arc::clone(&claude) as _);
    runtime.register_harness_turn_hook(Arc::clone(&codex) as _);
    assert_eq!(runtime.harness_turn_hooks().len(), 2);
    runtime.start().await.expect("start");

    harness
        .store
        .patch_session(
            &harness.session,
            SessionPatch {
                model: Some(json!({"providerID": "claude-acp", "id": "sonnet-4"})),
                ..SessionPatch::default()
            },
        )
        .await
        .expect("patch claude");
    harness.enqueue("hello claude").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle claude");

    harness
        .store
        .patch_session(
            &harness.session,
            SessionPatch {
                model: Some(json!({"providerID": "codex-acp", "id": "gpt-5"})),
                ..SessionPatch::default()
            },
        )
        .await
        .expect("patch codex");
    harness.enqueue("hello codex").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle codex");

    assert_eq!(claude.requests.lock().expect("claude reqs").len(), 1);
    assert_eq!(codex.requests.lock().expect("codex reqs").len(), 1);

    let claude_prompt = claude.requests.lock().expect("claude reqs")[0]
        .system_append
        .clone()
        .unwrap_or_default();
    let codex_prompt = codex.requests.lock().expect("codex reqs")[0]
        .system_append
        .clone()
        .unwrap_or_default();
    assert!(!claude_prompt.contains("Antigravity ACP"));
    assert!(!codex_prompt.contains("Antigravity ACP"));
}

#[tokio::test]
async fn acp_usage_events_emit_deltas_and_ignore_negative_or_rebound_values() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let hook = Arc::new(RecordingHook::new(
        "claude-acp",
        "Claude ACP",
        vec![
            HarnessStreamEvent::TextDelta("working".to_owned()),
            // 1) Initial cumulative usage: delta = (100, 20, 5, 10, 0.10)
            HarnessStreamEvent::Usage {
                input: 100,
                output: 20,
                reasoning: 5,
                cache_read: 10,
                cost: 0.10,
            },
            // 2) Exact duplicate: delta = 0 (must not emit)
            HarnessStreamEvent::Usage {
                input: 100,
                output: 20,
                reasoning: 5,
                cache_read: 10,
                cost: 0.10,
            },
            // 3) Rebound / negative / NaN values: clamped below high-water mark (must not emit)
            HarnessStreamEvent::Usage {
                input: 80,
                output: -5,
                reasoning: 2,
                cache_read: 4,
                cost: f64::NAN,
            },
            // 4) Interactive question requested and resolved cleanly
            HarnessStreamEvent::QuestionRequested {
                request_id: "q_1".to_owned(),
            },
            HarnessStreamEvent::QuestionResolved {
                request_id: "q_1".to_owned(),
            },
            // 5) Further cumulative increase: delta = (50, 10, 0, 5, 0.05)
            HarnessStreamEvent::Usage {
                input: 150,
                output: 30,
                reasoning: 5,
                cache_read: 15,
                cost: 0.15,
            },
            HarnessStreamEvent::TextEnd(String::new()),
        ],
        150,
        0.15,
    ));

    let runtime = harness.restart();
    runtime.set_harness_turn_hook(Arc::clone(&hook) as _);
    runtime.start().await.expect("start");

    harness
        .store
        .patch_session(
            &harness.session,
            SessionPatch {
                model: Some(json!({"providerID": "claude-acp", "id": "sonnet-4"})),
                ..SessionPatch::default()
            },
        )
        .await
        .expect("patch claude");
    harness.enqueue("measure usage").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let usage_events: Vec<Value> = harness
        .sink
        .events
        .lock()
        .expect("events")
        .iter()
        .filter(|env| env.kind == "session.usage.updated")
        .map(|env| env.data.clone())
        .collect();

    assert_eq!(
        usage_events.len(),
        2,
        "expected only two positive-delta usage events, got: {usage_events:#?}"
    );
    assert_eq!(usage_events[0]["tokens"]["input"], 100);
    assert_eq!(usage_events[0]["tokens"]["output"], 20);
    assert_eq!(usage_events[0]["tokens"]["reasoning"], 5);
    assert_eq!(usage_events[0]["tokens"]["cache"]["read"], 10);
    let c0 = usage_events[0]["cost"].as_f64().expect("cost 0");
    assert!((c0 - 0.10).abs() < 1e-9, "cost 0 = {c0}");

    assert_eq!(usage_events[1]["tokens"]["input"], 50);
    assert_eq!(usage_events[1]["tokens"]["output"], 10);
    assert_eq!(usage_events[1]["tokens"]["reasoning"], 0);
    assert_eq!(usage_events[1]["tokens"]["cache"]["read"], 5);
    let c1 = usage_events[1]["cost"].as_f64().expect("cost 1");
    assert!((c1 - 0.05).abs() < 1e-9, "cost 1 = {c1}");

    let total_input: i64 = usage_events
        .iter()
        .map(|e| e["tokens"]["input"].as_i64().unwrap_or(0))
        .sum();
    let total_cost: f64 = usage_events
        .iter()
        .map(|e| e["cost"].as_f64().unwrap_or(0.0))
        .sum();
    assert_eq!(total_input, 150);
    assert!((total_cost - 0.15).abs() < 1e-9);

    let session_row = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("get session")
        .expect("session exists");
    assert_eq!(session_row["tokens"]["input"], 150);
    assert_eq!(session_row["tokens"]["output"], 30);
    assert_eq!(session_row["tokens"]["reasoning"], 5);
    assert_eq!(session_row["tokens"]["cache"]["read"], 15);
    let stored_cost = session_row["cost"].as_f64().expect("stored cost");
    assert!(
        (stored_cost - 0.15).abs() < 1e-9,
        "stored_cost = {stored_cost}"
    );
}

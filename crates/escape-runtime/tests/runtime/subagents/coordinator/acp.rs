//! ACP coordinator waits for worker completion and Turn-2 synthesis.

use std::sync::Arc;
use std::time::Duration;

use escape_runtime::SubagentTools;
use serde_json::json;

use super::helpers::enable_l4;
use crate::support::*;

struct CoordinatorAcpHarness {
    tools: Arc<std::sync::OnceLock<(escape_runtime::Runtime, std::path::PathBuf)>>,
    organizer_turns: std::sync::atomic::AtomicUsize,
    prompts: std::sync::Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl escape_runtime::HarnessTurnHook for CoordinatorAcpHarness {
    fn handles(&self, model: &escape_types::ModelRef) -> bool {
        model.provider_id == "antigravity-acp"
    }

    fn resolve_model(
        &self,
        catalog: &escape_llm::Catalog,
        _reference: &str,
    ) -> Option<escape_llm::ResolvedModel> {
        let client =
            escape_llm::SharedLlmClient::new(escape_llm::LlmClient::new().expect("llm client"));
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
        self.prompts
            .lock()
            .expect("prompts")
            .push((request.agent_id.clone(), request.prompt_text.clone()));

        let text = if request.agent_id == "organizer" {
            let turn = self
                .organizer_turns
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if turn == 0 {
                let (runtime, workdir) = self.tools.get().expect("runtime set").clone();
                let spawn = SubagentTools::new(runtime)
                    .registry()
                    .get("subagent")
                    .cloned()
                    .expect("subagent tool");
                let ctx = escape_tools::ToolContext {
                    session_id: request.session_id.clone(),
                    directory: workdir.clone(),
                    cwd: workdir,
                    cancel: None,
                    whole_read: false,
                };
                spawn
                    .execute(
                        &ctx,
                        json!({
                            "agent": "general",
                            "description": "acp worker task",
                            "prompt": "Produce marker FACT_991",
                            "background": true,
                            "expectation": expectation(),
                        }),
                    )
                    .await
                    .expect("organizer spawns worker");
                "Turn 1 dispatched worker; awaiting peer synthesis.".to_owned()
            } else {
                format!("Synthesis complete: {}", request.prompt_text)
            }
        } else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            "Worker result marker: FACT_991".to_owned()
        };

        let _ = events.send(escape_runtime::HarnessStreamEvent::TextDelta(text));
        let _ = events.send(escape_runtime::HarnessStreamEvent::TextEnd(String::new()));
        escape_runtime::HarnessTurnOutcome {
            acp_session_id: Some(format!("acp_{}", request.session_id)),
            interrupted: false,
            finish: escape_types::message::FinishReason::Stop,
            raw_finish: None,
            error: None,
            input_tokens: 100,
            output_tokens: 40,
            reasoning_tokens: 0,
            cache_read_tokens: 0,
            cost: 0.0,
        }
    }
}

#[tokio::test]
async fn acp_coordinator_waits_for_worker_and_turn_two_synthesis_before_completing() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_org_acp",
                json!({
                    "agent": "organizer",
                    "description": "coordinate acp workers",
                    "prompt": "Delegate and synthesize FACT_991",
                    "background": false,
                    "expectation": expectation(),
                }),
            ),
            text_script("root finished with synthesized answer"),
        ],
        Arc::new(AllowAll),
        json!({
            "subagents": {
                "default_model": "antigravity-acp/gemini-2.5-pro",
                "agents": {
                    "organizer": { "model": "antigravity-acp/gemini-2.5-pro" }
                }
            }
        }),
        None,
    )
    .await;
    enable_l4(&harness).await;

    let runtime_cell = Arc::new(std::sync::OnceLock::new());
    let _ = runtime_cell.set((harness.runtime.clone(), harness.work.clone()));
    let hook = Arc::new(CoordinatorAcpHarness {
        tools: Arc::clone(&runtime_cell),
        organizer_turns: std::sync::atomic::AtomicUsize::new(0),
        prompts: std::sync::Mutex::new(Vec::new()),
    });
    harness
        .runtime
        .set_harness_turn_hook(Arc::clone(&hook) as _);

    harness.prompt("Run organizer coordination").await;

    let reqs = harness.model.requests();
    let seen_prompts = hook.prompts.lock().expect("prompts").clone();
    assert_eq!(
        reqs.len(),
        2,
        "root should make spawn call then final step; seen_prompts={seen_prompts:?}"
    );
    let org_result = reqs[1]
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|p| match p {
            escape_llm::ContentPart::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("subagent tool result to root");
    assert!(
        org_result.contains("Synthesis complete:") && org_result.contains("FACT_991"),
        "wait_child must hold across Turn-1 organizer yield until Turn-2 synthesis delivers FACT_991: {org_result}\nseen_prompts={seen_prompts:?}"
    );
}

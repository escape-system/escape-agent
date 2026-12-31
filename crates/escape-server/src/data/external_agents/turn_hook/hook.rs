//! [`HarnessTurnHook`] adapter bridging ANY [`ExternalAgentDriver`] to
//! `escape_runtime` chat turns.

use std::path::PathBuf;
use std::sync::Arc;

use escape_antigravity::acp::{
    AcpSessionPolicy, ExternalAgentDriver, PrepareExternalSessionRequest, PromptAttachment,
    SessionDisposition,
};
use escape_llm::{Catalog, ResolvedModel};
use escape_runtime::{
    HarnessCancelToken, HarnessPolicyNoteContext, HarnessStreamEvent, HarnessTurnHook,
    HarnessTurnOutcome, HarnessTurnRequest,
};
use escape_types::ModelRef;
use escape_types::message::FinishReason;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::events::{cleanup_permission_tasks, handle_driver_event};
use super::outcome::{
    UsageAccumulator, build_prompt_for_attempt, build_structured_error, error_outcome,
    map_stop_reason,
};

/// Adapts any [`ExternalAgentDriver`] to [`HarnessTurnHook`] for normal Chat sessions.
#[derive(Debug, Clone)]
pub struct UnifiedHarnessTurnHook {
    driver: Arc<dyn ExternalAgentDriver>,
}

impl UnifiedHarnessTurnHook {
    /// Creates a new chat turn bridge backed by `driver`.
    #[must_use]
    pub fn new(driver: Arc<dyn ExternalAgentDriver>) -> Self {
        Self { driver }
    }

    /// Underlying driver handle.
    #[must_use]
    pub fn driver(&self) -> &Arc<dyn ExternalAgentDriver> {
        &self.driver
    }
}

#[async_trait::async_trait]
impl HarnessTurnHook for UnifiedHarnessTurnHook {
    fn handles(&self, model: &ModelRef) -> bool {
        model.provider_id == self.driver.provider_id()
    }

    fn runtime_label(&self) -> &str {
        self.driver.runtime_label()
    }

    fn policy_prompt_notes(&self, _context: &HarnessPolicyNoteContext<'_>) -> Option<String> {
        self.driver.policy_prompt_notes()
    }

    fn resolve_model(&self, catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
        self.driver
            .resolve_catalog_model(catalog, reference)
            .or_else(|| self.driver.fallback_resolved_model(reference))
    }

    fn dynamic_models(&self) -> Vec<escape_llm::ModelInfo> {
        self.driver.models()
    }

    fn pool_health(&self, now_ms: i64) -> Vec<escape_tools::key_health::KeyHealthProvider> {
        self.driver.pool_health(now_ms).into_iter().collect()
    }

    #[allow(clippy::too_many_lines)]
    async fn run_turn(
        &self,
        request: HarnessTurnRequest,
        cancel: HarnessCancelToken,
        events: mpsc::UnboundedSender<HarnessStreamEvent>,
    ) -> HarnessTurnOutcome {
        let cwd = PathBuf::from(&request.directory);
        let attachments: Vec<PromptAttachment> = request
            .attachments
            .iter()
            .map(|att| PromptAttachment {
                mime_type: Some(att.mime_type.clone()),
                file_name: att.filename.clone(),
                path: None,
                base64_data: Some(att.data.clone()),
                text_utf8: None,
            })
            .collect();

        let mut existing_session_id = request.acp_session_id.clone();
        let mut latest_usage = UsageAccumulator::default();
        let max_attempts = self.driver.max_turn_attempts().clamp(2, 8);

        let canonical_agent = escape_config::normalize_agent_id(&request.agent_id);
        let policy = AcpSessionPolicy {
            escape_session_id: Some(request.session_id.clone()),
            restrict_direct_tools: request.root_tools_mode
                == escape_config::RootToolsMode::Orchestrator,
            read_only_direct_tools: !request.restricts_root_tools && canonical_agent == "organizer",
            policy_key: Some(request.policy_signature.clone()),
        };

        for attempt in 0..max_attempts {
            let prepare_req = PrepareExternalSessionRequest {
                cwd: cwd.clone(),
                existing_session_id: existing_session_id.clone(),
                session_mode: Some("default".to_owned()),
                model_id: request.model.id.clone(),
                variant: request.model.variant.clone(),
                system_append: request.system_append.clone(),
                policy: policy.clone(),
            };
            let (summary, created_fresh) =
                match self.driver.prepare_chat_session(&prepare_req).await {
                    Ok(prepared) => prepared,
                    Err(err) => {
                        return error_outcome(existing_session_id, err.to_string(), latest_usage);
                    }
                };

            let prompt_for_attempt = build_prompt_for_attempt(
                &request,
                created_fresh,
                attempt == 1,
                summary.system_prompt_appended,
            );

            let active_sid = summary.session_id.clone();
            let mut rx = self.driver.subscribe();
            let prompt_fut =
                self.driver
                    .send_prompt(&active_sid, &prompt_for_attempt, &attachments);
            tokio::pin!(prompt_fut);

            let mut emitted_output = false;
            let mut permission_tasks = JoinSet::new();
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        cleanup_permission_tasks(&mut permission_tasks).await;
                        let _ = self.driver.cancel_prompt(&active_sid).await;
                        return HarnessTurnOutcome {
                            acp_session_id: Some(active_sid.clone()),
                            interrupted: true,
                            finish: FinishReason::Unknown,
                            raw_finish: Some("cancelled".to_owned()),
                            error: None,
                            input_tokens: latest_usage.input,
                            output_tokens: latest_usage.output,
                            reasoning_tokens: latest_usage.reasoning,
                            cache_read_tokens: latest_usage.cache_read,
                            cost: latest_usage.cost,
                        };
                    }
                    res = &mut prompt_fut => break res,
                    ev = rx.recv() => {
                        match ev {
                            Ok(mgr_ev) => {
                                handle_driver_event(
                                    &self.driver,
                                    &request,
                                    &active_sid,
                                    mgr_ev,
                                    &events,
                                    &mut emitted_output,
                                    &mut latest_usage,
                                    &mut permission_tasks,
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::error!(
                                    runtime = %self.driver.runtime_label(),
                                    session_id = %active_sid,
                                    skipped,
                                    "external agent turn hook lagged behind session event stream; failing turn to avoid dropped permission request"
                                );
                                cleanup_permission_tasks(&mut permission_tasks).await;
                                let _ = self.driver.cancel_prompt(&active_sid).await;
                                return error_outcome(
                                    Some(active_sid.clone()),
                                    format!(
                                        "{} event stream lagged by {skipped} events; turn cancelled to avoid missing a permission request",
                                        self.driver.runtime_label()
                                    ),
                                    latest_usage,
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                        }
                    }
                }
            };

            while let Ok(mgr_ev) = rx.try_recv() {
                handle_driver_event(
                    &self.driver,
                    &request,
                    &active_sid,
                    mgr_ev,
                    &events,
                    &mut emitted_output,
                    &mut latest_usage,
                    &mut permission_tasks,
                );
            }
            cleanup_permission_tasks(&mut permission_tasks).await;

            let prompt_outcome = match outcome {
                Ok(out) => out,
                Err(err) => {
                    return error_outcome(Some(active_sid.clone()), err.to_string(), latest_usage);
                }
            };

            if let Some(fail) = prompt_outcome.failure {
                if attempt + 1 < max_attempts
                    && !emitted_output
                    && prompt_outcome.rotated_to_profile.is_some()
                {
                    existing_session_id = None;
                    continue;
                }
                let broken = fail.disposition == SessionDisposition::Broken;
                if broken {
                    let _ = self.driver.close_session(&prompt_outcome.session_id).await;
                }
                return HarnessTurnOutcome {
                    acp_session_id: (!broken).then_some(prompt_outcome.session_id),
                    interrupted: false,
                    finish: FinishReason::Error,
                    raw_finish: Some(prompt_outcome.stop_reason),
                    error: Some(build_structured_error(&fail)),
                    input_tokens: latest_usage.input,
                    output_tokens: latest_usage.output,
                    reasoning_tokens: latest_usage.reasoning,
                    cache_read_tokens: latest_usage.cache_read,
                    cost: latest_usage.cost,
                };
            }

            if latest_usage.any_nonzero() {
                let _ = events.send(HarnessStreamEvent::Usage {
                    input: latest_usage.input,
                    output: latest_usage.output,
                    reasoning: latest_usage.reasoning,
                    cache_read: latest_usage.cache_read,
                    cost: latest_usage.cost,
                });
            }

            let stop = prompt_outcome.stop_reason;
            return HarnessTurnOutcome {
                acp_session_id: Some(prompt_outcome.session_id),
                interrupted: stop == "cancelled",
                finish: map_stop_reason(&stop),
                raw_finish: Some(stop),
                error: None,
                input_tokens: latest_usage.input,
                output_tokens: latest_usage.output,
                reasoning_tokens: latest_usage.reasoning,
                cache_read_tokens: latest_usage.cache_read,
                cost: latest_usage.cost,
            };
        }

        error_outcome(
            existing_session_id,
            format!(
                "{} turn failed after profile rotation",
                self.driver.runtime_label()
            ),
            latest_usage,
        )
    }
}

//! [`HarnessTurnHook`] adapter bridging `"antigravity-acp"` chat turns to
//! [`AntigravityAcpManager`].

use std::path::PathBuf;
use std::sync::Arc;

use escape_antigravity::acp::{
    ACP_PROVIDER_ID, AcpSessionPolicy, AntigravityAcpManager, PromptAttachment,
    fallback_resolved_model, normalize_acp_model_id,
};
use escape_llm::{Catalog, ResolvedModel};
use escape_runtime::{
    HarnessCancelToken, HarnessStreamEvent, HarnessTurnHook, HarnessTurnOutcome, HarnessTurnRequest,
};
use escape_types::ModelRef;
use escape_types::message::FinishReason;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::events::{cleanup_permission_tasks, handle_manager_event};
use super::outcome::{
    UsageAccumulator, build_acp_structured_error, build_prompt_for_attempt, error_outcome,
    map_stop_reason,
};

/// Adapts [`AntigravityAcpManager`] to [`HarnessTurnHook`] for normal Chat sessions.
#[derive(Debug, Clone)]
pub struct AntigravityAcpTurnHook {
    acp: Arc<AntigravityAcpManager>,
}

impl AntigravityAcpTurnHook {
    /// Creates a new chat turn bridge backed by `acp`.
    #[must_use]
    pub fn new(acp: Arc<AntigravityAcpManager>) -> Self {
        Self { acp }
    }
}

#[async_trait::async_trait]
impl HarnessTurnHook for AntigravityAcpTurnHook {
    fn handles(&self, model: &ModelRef) -> bool {
        model.provider_id == ACP_PROVIDER_ID
    }

    fn resolve_model(&self, catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
        if let Some(resolved) = self.acp.resolve_catalog_model(catalog, reference) {
            return Some(resolved);
        }
        let suffix = reference.trim().strip_prefix("antigravity-acp/")?;
        let (clean_id, variant) = normalize_acp_model_id(suffix);
        if clean_id.is_empty() {
            return None;
        }
        Some(fallback_resolved_model(clean_id, variant))
    }

    fn dynamic_models(&self) -> Vec<escape_llm::ModelInfo> {
        self.acp.acp_model_infos()
    }

    fn pool_health(&self, now_ms: i64) -> Vec<escape_tools::key_health::KeyHealthProvider> {
        let keys: Vec<escape_tools::key_health::KeyHealthKey> = self
            .acp
            .list_profiles()
            .into_iter()
            .filter(|snap| snap.signed_in || snap.active || snap.cooldown_until_ms.is_some())
            .map(|snap| {
                let cooling = snap.cooldown_until_ms.is_some_and(|until| until > now_ms);
                escape_tools::key_health::KeyHealthKey {
                    credential_id: Some(snap.id),
                    label: snap.label,
                    active: snap.active,
                    limited: cooling,
                    cooldown_until_ms: cooling.then_some(snap.cooldown_until_ms).flatten(),
                    kind: cooling.then_some(snap.cooldown_reason).flatten(),
                    failures: cooling.then_some(snap.failures).filter(|&n| n > 0),
                    source: Some(
                        match snap.auth_method {
                            escape_antigravity::acp::AntigravityAuthMethod::AgentPlatform => {
                                "agent-platform"
                            }
                            other if other.uses_browser() => "oauth",
                            _ => "key",
                        }
                        .to_owned(),
                    ),
                }
            })
            .collect();
        if keys.is_empty() {
            Vec::new()
        } else {
            vec![escape_tools::key_health::KeyHealthProvider {
                provider_id: ACP_PROVIDER_ID.to_owned(),
                keys,
            }]
        }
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
        let max_attempts = self.acp.list_profiles().len().clamp(2, 8);

        let canonical_agent = escape_config::normalize_agent_id(&request.agent_id);
        // P0-5: Complex L>=2 only restricts side-effecting mutation tools
        // (`write`/`edit`/`patch`/`symbol_edit` + native write/edit tools),
        // enforced by `decide_acp_permission` and the runtime MCP bridge.
        // Core direct read/search/shell/verify/coordinate tools stay available,
        // so direct-tool session policy is not blanket-disabled at Complex root.
        let policy = AcpSessionPolicy {
            escape_session_id: Some(request.session_id.clone()),
            restrict_direct_tools: request.root_tools_mode
                == escape_config::RootToolsMode::Orchestrator,
            read_only_direct_tools: !request.restricts_root_tools && canonical_agent == "organizer",
            policy_key: Some(request.policy_signature.clone()),
        };

        for attempt in 0..max_attempts {
            let (summary, created_fresh) = match self
                .acp
                .prepare_chat_session_with_policy(
                    &cwd,
                    existing_session_id.as_deref(),
                    Some("default"),
                    &request.model.id,
                    request.model.variant.as_deref(),
                    request.system_append.as_deref(),
                    policy.clone(),
                )
                .await
            {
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
            let mut rx = self.acp.subscribe();
            let prompt_fut = self
                .acp
                .send_prompt(&active_sid, &prompt_for_attempt, &attachments);
            tokio::pin!(prompt_fut);

            let mut emitted_output = false;
            let mut permission_tasks = JoinSet::new();
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        cleanup_permission_tasks(&mut permission_tasks).await;
                        let _ = self.acp.cancel_prompt(&active_sid).await;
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
                                handle_manager_event(
                                    &self.acp,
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
                                    session_id = %active_sid,
                                    skipped,
                                    "ACP turn hook lagged behind session event stream; failing turn to avoid dropped permission request"
                                );
                                cleanup_permission_tasks(&mut permission_tasks).await;
                                let _ = self.acp.cancel_prompt(&active_sid).await;
                                return error_outcome(
                                    Some(active_sid.clone()),
                                    format!(
                                        "Antigravity ACP event stream lagged by {skipped} events; turn cancelled to avoid missing a permission request"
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
                handle_manager_event(
                    &self.acp,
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
                let broken =
                    fail.disposition == escape_antigravity::acp::SessionDisposition::Broken;
                if broken {
                    let _ = self.acp.close_session(&prompt_outcome.session_id).await;
                }
                return HarnessTurnOutcome {
                    acp_session_id: (!broken).then_some(prompt_outcome.session_id),
                    interrupted: false,
                    finish: FinishReason::Error,
                    raw_finish: Some(prompt_outcome.stop_reason),
                    error: Some(build_acp_structured_error(&fail)),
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
            "Antigravity ACP turn failed after profile rotation".to_owned(),
            latest_usage,
        )
    }
}

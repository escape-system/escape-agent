//! `oc_runtime::HarnessTurnHook` implementation delegating `"antigravity-acp"`
//! chat turns to [`AntigravityAcpManager`] without bypassing `agy acp`'s own
//! agent loop, tools, or isolated OAuth state (`docs/31-antigravity-acp.md`).

use std::path::PathBuf;
use std::sync::Arc;

use oc_antigravity::acp::outcome::{TurnOutcomeClassification, parse_rfc3339_utc_ms};
use oc_antigravity::acp::{
    ACP_PROVIDER_ID, AcpManagerEvent, AntigravityAcpManager, PromptAttachment,
    fallback_resolved_model, normalize_acp_model_id,
};
use oc_llm::{Catalog, ResolvedModel};
use oc_runtime::{
    HarnessCancelToken, HarnessStreamEvent, HarnessToolStatus, HarnessTurnHook, HarnessTurnOutcome,
    HarnessTurnRequest, PermissionAsk, PermissionDecision,
};
use oc_types::ModelRef;
use oc_types::message::{FinishReason, StructuredError};
use serde_json::{Value, json};
use tokio::sync::mpsc;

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

    fn pool_health(&self, now_ms: i64) -> Vec<oc_tools::key_health::KeyHealthProvider> {
        let keys: Vec<oc_tools::key_health::KeyHealthKey> = self
            .acp
            .list_profiles()
            .into_iter()
            .filter(|snap| snap.signed_in || snap.active || snap.cooldown_until_ms.is_some())
            .map(|snap| {
                let cooling = snap.cooldown_until_ms.is_some_and(|until| until > now_ms);
                oc_tools::key_health::KeyHealthKey {
                    credential_id: Some(snap.id),
                    label: snap.label,
                    active: snap.active,
                    limited: cooling,
                    cooldown_until_ms: cooling.then_some(snap.cooldown_until_ms).flatten(),
                    kind: cooling.then_some(snap.cooldown_reason).flatten(),
                    failures: cooling.then_some(snap.failures).filter(|&n| n > 0),
                    source: Some(
                        if snap.auth_method.uses_browser() {
                            "oauth"
                        } else {
                            "key"
                        }
                        .to_owned(),
                    ),
                }
            })
            .collect();
        if keys.is_empty() {
            Vec::new()
        } else {
            vec![oc_tools::key_health::KeyHealthProvider {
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

        for attempt in 0..max_attempts {
            let prompt_for_attempt = match (attempt, existing_session_id.as_deref()) {
                (0, None) | (1, _) => match request.transcript_summary.as_deref() {
                    Some(summary) if !summary.trim().is_empty() => format!(
                        "<conversation_history>\n{summary}\n</conversation_history>\n\n{}",
                        request.prompt_text
                    ),
                    _ => request.prompt_text.clone(),
                },
                _ => request.prompt_text.clone(),
            };

            let (summary, _) = match self
                .acp
                .prepare_chat_session(
                    &cwd,
                    existing_session_id.as_deref(),
                    Some("default"),
                    &request.model.id,
                    request.model.variant.as_deref(),
                    request.system_append.as_deref(),
                )
                .await
            {
                Ok(prepared) => prepared,
                Err(err) => {
                    return error_outcome(existing_session_id, err.to_string(), latest_usage);
                }
            };

            let active_sid = summary.session_id.clone();
            let mut rx = self.acp.subscribe();
            let prompt_fut = self
                .acp
                .send_prompt(&active_sid, &prompt_for_attempt, &attachments);
            tokio::pin!(prompt_fut);

            let mut emitted_output = false;
            let outcome = loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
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
                        if let Ok(mgr_ev) = ev {
                            handle_manager_event(
                                &self.acp,
                                &request,
                                &active_sid,
                                mgr_ev,
                                &events,
                                &mut emitted_output,
                                &mut latest_usage,
                            );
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
                );
            }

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
                return HarnessTurnOutcome {
                    acp_session_id: Some(prompt_outcome.session_id),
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

#[derive(Debug, Default, Clone, Copy)]
struct UsageAccumulator {
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cost: f64,
}

impl UsageAccumulator {
    fn any_nonzero(self) -> bool {
        self.input > 0
            || self.output > 0
            || self.reasoning > 0
            || self.cache_read > 0
            || self.cost > 0.0
    }
}

fn build_acp_structured_error(fail: &TurnOutcomeClassification) -> StructuredError {
    let mut parts = vec![fail.message.clone()];
    if let Some(code) = &fail.code
        && !code.is_empty()
    {
        parts.push(format!("code: {code}"));
    }
    if let Some(reset_at) = &fail.reset_at
        && !reset_at.is_empty()
    {
        parts.push(format!("resetAt: {reset_at}"));
    }
    if let Some(url) = &fail.verification_url
        && !url.is_empty()
    {
        parts.push(format!("verificationUrl: {url}"));
    }
    let mut err = StructuredError::new("ProviderError", parts.join(" | "));
    if let Some(reset_ms) = fail.reset_at.as_deref().and_then(parse_rfc3339_utc_ms) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        if reset_ms > now_ms {
            err.retry_after_ms = Some(reset_ms - now_ms);
        }
    }
    err
}

fn error_outcome(
    acp_session_id: Option<String>,
    message: String,
    usage: UsageAccumulator,
) -> HarnessTurnOutcome {
    HarnessTurnOutcome {
        acp_session_id,
        interrupted: false,
        finish: FinishReason::Error,
        raw_finish: None,
        error: Some(StructuredError::new("ProviderError", message)),
        input_tokens: usage.input,
        output_tokens: usage.output,
        reasoning_tokens: usage.reasoning,
        cache_read_tokens: usage.cache_read,
        cost: usage.cost,
    }
}

fn map_stop_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" => FinishReason::Stop,
        "max_tokens" => FinishReason::Length,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}

fn handle_manager_event(
    acp: &Arc<AntigravityAcpManager>,
    request: &HarnessTurnRequest,
    active_sid: &str,
    event: AcpManagerEvent,
    tx: &mpsc::UnboundedSender<HarnessStreamEvent>,
    emitted_output: &mut bool,
    usage: &mut UsageAccumulator,
) {
    match event {
        AcpManagerEvent::SessionUpdate { session_id, update } if session_id == active_sid => {
            project_session_update(&update, tx, emitted_output, usage);
        }
        AcpManagerEvent::PermissionRequested { request: perm } if perm.session_id == active_sid => {
            let acp = Arc::clone(acp);
            let req = request.clone();
            tokio::spawn(async move {
                let allow_opt = perm
                    .options
                    .iter()
                    .find(|o| matches!(o.kind.as_str(), "allow_once" | "allow_always"))
                    .map(|o| o.option_id.clone());
                let reject_opt = perm
                    .options
                    .iter()
                    .find(|o| matches!(o.kind.as_str(), "reject_once" | "reject_always"))
                    .map(|o| o.option_id.clone());

                let chosen = if req.permission_auto_allow {
                    allow_opt
                } else {
                    let decision = req
                        .permissions
                        .resolve(PermissionAsk {
                            session_id: req.session_id.clone(),
                            message_id: req.assistant_message_id.clone(),
                            tool_call_id: perm.tool_call_id.clone(),
                            tool: perm.kind.clone().unwrap_or_else(|| "acp".to_owned()),
                            action: perm.kind.clone().unwrap_or_else(|| "acp".to_owned()),
                            resources: perm.command.clone().into_iter().collect(),
                            message: perm.title.clone(),
                        })
                        .await;
                    match decision {
                        PermissionDecision::Allow => allow_opt,
                        PermissionDecision::Deny { .. } => reject_opt,
                    }
                };
                let _ = acp
                    .reply_permission(&perm.request_id, chosen.as_deref())
                    .await;
            });
        }
        _ => {}
    }
}

fn project_session_update(
    update: &Value,
    tx: &mpsc::UnboundedSender<HarnessStreamEvent>,
    emitted_output: &mut bool,
    usage: &mut UsageAccumulator,
) {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = chunk_text(update) {
                *emitted_output = true;
                let _ = tx.send(HarnessStreamEvent::TextDelta(text));
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = chunk_text(update) {
                *emitted_output = true;
                let _ = tx.send(HarnessStreamEvent::ReasoningDelta(text));
            }
        }
        "tool_call" => {
            let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            *emitted_output = true;
            let name = update
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| update.get("title").and_then(Value::as_str))
                .unwrap_or("tool")
                .to_owned();
            let input = update.get("rawInput").cloned().unwrap_or_else(|| json!({}));
            let _ = tx.send(HarnessStreamEvent::ToolCallStart {
                id: id.to_owned(),
                name: name.clone(),
                input,
            });
            if let Some(status) = parse_tool_status(update.get("status").and_then(Value::as_str))
                && matches!(
                    status,
                    HarnessToolStatus::Completed | HarnessToolStatus::Failed
                )
            {
                let output = extract_tool_output(update);
                let error = (status == HarnessToolStatus::Failed)
                    .then(|| output.clone().unwrap_or_else(|| format!("{name} failed")));
                let _ = tx.send(HarnessStreamEvent::ToolCallUpdate {
                    id: id.to_owned(),
                    status,
                    name: Some(name),
                    input: update.get("rawInput").cloned(),
                    output,
                    error,
                    metadata: update.get("title").map(|t| json!({ "title": t })),
                });
            }
        }
        "tool_call_update" => {
            let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            let status = parse_tool_status(update.get("status").and_then(Value::as_str))
                .unwrap_or(HarnessToolStatus::InProgress);
            let output = extract_tool_output(update);
            let name = update
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| update.get("title").and_then(Value::as_str))
                .map(str::to_owned);
            let error = (status == HarnessToolStatus::Failed).then(|| {
                output
                    .clone()
                    .or_else(|| name.clone())
                    .unwrap_or_else(|| "tool failed".to_owned())
            });
            let _ = tx.send(HarnessStreamEvent::ToolCallUpdate {
                id: id.to_owned(),
                status,
                name,
                input: update.get("rawInput").cloned(),
                output,
                error,
                metadata: update.get("title").map(|t| json!({ "title": t })),
            });
        }
        "usage_update" => update_usage_accumulator(update, usage),
        _ => {}
    }
}

fn first_positive_i64(update: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| update.get(*key).and_then(Value::as_i64))
        .filter(|&v| v > 0)
}

fn update_usage_accumulator(update: &Value, usage: &mut UsageAccumulator) {
    if let Some(used) = first_positive_i64(update, &["used", "inputTokens", "input_tokens"]) {
        usage.input = used;
    }
    if let Some(output) = first_positive_i64(update, &["output", "outputTokens", "output_tokens"]) {
        usage.output = output;
    }
    if let Some(reasoning) = first_positive_i64(
        update,
        &[
            "reasoning",
            "thoughts",
            "reasoningTokens",
            "reasoning_tokens",
        ],
    ) {
        usage.reasoning = reasoning;
    }
    if let Some(cache_read) =
        first_positive_i64(update, &["cacheRead", "cache_read", "cachedTokens"])
    {
        usage.cache_read = cache_read;
    }
    if let Some(amount) = update.pointer("/cost/amount").and_then(Value::as_f64)
        && amount.is_finite()
        && amount >= 0.0
    {
        usage.cost = amount;
    }
}

fn chunk_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) == Some("text") {
        return content
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    None
}

fn parse_tool_status(raw: Option<&str>) -> Option<HarnessToolStatus> {
    match raw? {
        "pending" => Some(HarnessToolStatus::Pending),
        "in_progress" => Some(HarnessToolStatus::InProgress),
        "completed" => Some(HarnessToolStatus::Completed),
        "failed" => Some(HarnessToolStatus::Failed),
        _ => None,
    }
}

fn extract_tool_output(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        match raw {
            Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
            Value::Object(obj) => {
                for key in ["output", "stdout", "text", "content", "message", "error"] {
                    if let Some(val) = obj.get(key).and_then(Value::as_str)
                        && !val.trim().is_empty()
                    {
                        return Some(val.to_owned());
                    }
                }
                if let Ok(pretty) = serde_json::to_string_pretty(raw) {
                    return Some(pretty);
                }
            }
            _ => {}
        }
    }
    let items = update.get("content").and_then(Value::as_array)?;
    let mut parts = Vec::new();
    for item in items {
        if let Some(text) = item
            .pointer("/content/text")
            .and_then(Value::as_str)
            .or_else(|| item.get("text").and_then(Value::as_str))
            && !text.trim().is_empty()
        {
            parts.push(text.to_owned());
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

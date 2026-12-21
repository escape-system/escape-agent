use std::sync::Arc;

use escape_llm::{ContentPart, LlmMessage, LlmOptions, LlmRequest};
use escape_types::ModelRef;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::assistant::AssistantState;
use super::super::request_envelope::RequestEnvelopeSeed;
use super::super::types::{ResolvedTurn, StepAttempt, StepRun, StreamFailure};
use super::retry::{
    TRANSPORT_RETRY_BASE_MS, is_transport_retryable, key_failure_kind, restore_retry_after_hint,
};
use super::{MAX_KEY_ATTEMPTS, TRANSPORT_MAX_ATTEMPTS};

impl Runtime {
    /// Stream one step using only the resolved model (rotating healthy pool
    /// keys on that same model via `stream_model_attempts`). Automatic fallback
    /// to other models in `models.chain` is disabled so errors surface directly
    /// to the caller/main agent.
    #[allow(clippy::too_many_lines)]
    pub(in crate::turn) async fn stream_step(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        messages: Vec<LlmMessage>,
        final_call: bool,
        cancel: &Arc<CancelToken>,
        envelope: RequestEnvelopeSeed,
    ) -> Result<StepRun, RuntimeError> {
        let mut reuse: Option<AssistantState> = None;
        let attempt = self
            .stream_model_attempts(
                session,
                turn,
                &turn.model,
                &turn.model_ref,
                messages,
                final_call,
                cancel,
                &mut reuse,
                envelope,
            )
            .await?;
        let failure = match attempt {
            StepAttempt::Done(run) => return Ok(run),
            StepAttempt::Retry(failure) => failure,
        };
        if failure.kind == escape_llm::FailureKind::ModelUnavailable {
            self.model_health().mark(
                &format!("{}/{}", turn.model_ref.provider_id, turn.model_ref.id),
                escape_llm::FailureKind::ModelUnavailable,
                escape_types::now_millis(),
                Some(failure.error.to_string()),
            );
        }
        let StreamFailure {
            error,
            state,
            kind: _,
            retry_after_ms,
            reusable: _,
        } = failure;
        let error = restore_retry_after_hint(error, retry_after_ms);
        let original = RuntimeError::Llm(error);
        let tokens = state.tokens.clone();
        let cost = escape_types::serde_helpers::finite_f64(state.cost.unwrap_or(0.0));
        let mut structured = original.structured();
        if structured.retry_after_ms.is_none() {
            structured.retry_after_ms = retry_after_ms.and_then(|ms| i64::try_from(ms).ok());
        }
        self.fail_step(session, turn, state, structured, tokens, cost)
            .await?;
        Err(original)
    }

    /// One model candidate with credential rotation.
    ///
    /// The pool is ordered by [`escape_llm::KeyPool::select`] (active key first,
    /// cooling keys removed). Each key gets one attempt on the SAME model and the
    /// SAME assistant row: a key-level failure marks the key, moves the durable
    /// primary pointer when the dead key was primary, and retries immediately.
    ///
    /// A key rotation is not a model fallback: no `session.model.fallback` event
    /// is published here, and `models.chain` is untouched. When every key is
    /// exhausted the last failure is returned to [`Runtime::stream_step`],
    /// which surfaces it to the caller without switching models.
    /// `MAX_KEY_ATTEMPTS` bounds the work even if a pool somehow reports more
    /// keys than that.
    async fn prepare_retry_draft(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        failure: StreamFailure,
        _transport_retryable: bool,
    ) -> Result<Option<AssistantState>, RuntimeError> {
        if failure.reusable {
            let mut state = failure.state;
            if !state.content.is_empty() || state.streamed.is_some() {
                state.reset_for_retry();
            }
            return Ok(Some(state));
        }
        let original = RuntimeError::Llm(failure.error);
        let tokens = failure.state.tokens.clone();
        let cost = escape_types::serde_helpers::finite_f64(failure.state.cost.unwrap_or(0.0));
        let mut structured = original.structured();
        if structured.retry_after_ms.is_none() {
            structured.retry_after_ms =
                failure.retry_after_ms.and_then(|ms| i64::try_from(ms).ok());
        }
        self.fail_step(session, turn, failure.state, structured, tokens, cost)
            .await?;
        Ok(None)
    }

    async fn sleep_transport_backoff(
        &self,
        session: &str,
        provider: &str,
        round: usize,
        retry_after_ms: Option<u64>,
        error_text: &str,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), RuntimeError> {
        let base_ms = TRANSPORT_RETRY_BASE_MS * u64::try_from(round + 1).unwrap_or(1);
        let hinted_ms = retry_after_ms.map_or(0, |ms| ms.min(60_000));
        let wait_ms = base_ms.max(hinted_ms);
        tracing::warn!(
            session = %session,
            provider = %provider,
            attempt = round + 1,
            wait_ms,
            error = %error_text,
            "retrying stream step after transient transport/empty failure"
        );
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(RuntimeError::Cancelled),
            () = self.inner.shutdown.cancelled() => Err(RuntimeError::Shutdown),
            () = tokio::time::sleep(std::time::Duration::from_millis(wait_ms)) => Ok(()),
        }
    }

    fn build_step_request(
        &self,
        turn: &ResolvedTurn,
        session: &str,
        model: &escape_llm::ResolvedModel,
        model_ref: &ModelRef,
        messages: Vec<LlmMessage>,
        final_call: bool,
    ) -> LlmRequest {
        let merged = self.inner.config.config.merged();
        let thinking_cap = merged
            .pointer(&format!("/agents/{}/thinking_cap", turn.agent_id))
            .or_else(|| merged.pointer("/models/thinking_cap"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let store = merged
            .pointer(&format!("/providers/{}/store", model.provider.id))
            .or_else(|| merged.pointer("/models/store"))
            .and_then(serde_json::Value::as_bool);
        let settings_thinking = model
            .settings()
            .get("thinkingConfig")
            .and_then(|cfg| cfg.get("thinkingLevel"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let timeouts = escape_llm::Timeouts::for_variant(
            model_ref.variant.as_deref(),
            settings_thinking.as_deref(),
        );
        let messages = prune_superseded_file_reads(cap_replay_media(
            downgrade_unsupported_modalities(model, messages),
        ));
        LlmRequest {
            model: model.clone(),
            system: turn.system.clone(),
            messages,
            tools: turn.tools.clone(),
            options: LlmOptions {
                api_key: None,
                credential_id: model_ref.credential_id.clone(),
                temperature: turn.agent_request.temperature,
                top_p: turn.agent_request.top_p,
                headers: turn.agent_request.headers.clone(),
                tool_choice: final_call.then(|| "none".to_owned()),
                cache_key: Some(session.to_owned()),
                store,
                thinking_cap,
                timeouts: Some(timeouts),
                ..LlmOptions::default()
            },
        }
    }

    /// Opt-in BYOK closed-model key forwarding for Fireworks / Nexus Auto or
    /// gateways with `fireworksGateway: true`. Secrets stay strictly in-memory
    /// on the outbound request headers and never enter config or logs.
    async fn attach_forwarded_provider_keys(
        &self,
        request: &mut LlmRequest,
        model: &escape_llm::ResolvedModel,
        now_ms: i64,
    ) {
        let settings = model.settings();
        let is_target = escape_llm::is_fireworks_route(&model.provider.id, &model.base_url)
            || settings
                .get("fireworksGateway")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        if !is_target {
            return;
        }
        let targets = forwarded_provider_targets(settings.get("forwardProviderKeys"));
        if targets.is_empty() {
            return;
        }
        let model_headers = model.headers();
        for (upstream, header_name) in targets {
            let already_set = model_headers
                .keys()
                .chain(request.options.headers.keys())
                .any(|name| name.eq_ignore_ascii_case(header_name));
            if already_set {
                continue;
            }
            if let super::super::session::CredentialPoolStatus::Ready(keys) = self
                .credential_pool_status_for(upstream, None, now_ms)
                .await
                && let Some(first) = keys.first()
            {
                let secret = first.secret().trim();
                if !secret.is_empty() {
                    request
                        .options
                        .headers
                        .insert(header_name.to_owned(), secret.to_owned());
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn stream_model_attempts(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        model: &escape_llm::ResolvedModel,
        model_ref: &ModelRef,
        messages: Vec<LlmMessage>,
        final_call: bool,
        cancel: &Arc<CancelToken>,
        reuse: &mut Option<AssistantState>,
        envelope: RequestEnvelopeSeed,
    ) -> Result<StepAttempt, RuntimeError> {
        let provider = model.provider.id.clone();
        let now_ms = escape_types::now_millis();
        // The request is built once, here, so the transport-hook probe below and
        // the dispatch in `stream_once` cannot disagree about it.
        let mut base_request =
            self.build_step_request(turn, session, model, model_ref, messages, final_call);
        self.attach_forwarded_provider_keys(&mut base_request, model, now_ms)
            .await;
        let hook_owns_pool = self
            .inner
            .config
            .client
            .hook()
            .is_some_and(|hook| hook.handles(&base_request));
        let pool = if hook_owns_pool {
            Vec::new()
        } else {
            match self
                .credential_pool_status_for(&provider, model_ref.credential_id.as_deref(), now_ms)
                .await
            {
                super::super::session::CredentialPoolStatus::Ready(keys) => keys,
                super::super::session::CredentialPoolStatus::Empty => Vec::new(),
                super::super::session::CredentialPoolStatus::AllCooling {
                    kind,
                    retry_after_ms,
                } => {
                    return Err(RuntimeError::Llm(Runtime::all_cooling_llm_error(
                        &provider,
                        kind,
                        retry_after_ms,
                    )));
                }
            }
        };
        let attempts: Vec<Option<escape_llm::PoolKey>> = if pool.is_empty() {
            vec![None]
        } else {
            pool.into_iter().take(MAX_KEY_ATTEMPTS).map(Some).collect()
        };
        let total = attempts.len();
        let mut eligible = vec![true; total];
        let mut last: Option<StreamFailure> = None;

        'rounds: for transport_round in 0..TRANSPORT_MAX_ATTEMPTS {
            let round_now_ms = escape_types::now_millis();
            let active_indices: Vec<usize> = (0..total).filter(|&i| eligible[i]).collect();
            if active_indices.is_empty() {
                break;
            }
            let active_len = active_indices.len();
            for (pos, index) in active_indices.into_iter().enumerate() {
                let candidate = &attempts[index];
                let api_key = candidate.as_ref().map(|entry| entry.secret().to_owned());
                let credential_id = candidate
                    .as_ref()
                    .and_then(|entry| entry.credential_id.clone());
                let attempt = self
                    .stream_once(
                        session,
                        turn,
                        model_ref,
                        &base_request,
                        cancel,
                        reuse.take(),
                        api_key,
                        credential_id.clone(),
                        envelope.clone(),
                    )
                    .await?;
                let failure = match attempt {
                    StepAttempt::Done(run) => {
                        if candidate.is_some() {
                            self.key_pool()
                                .clear_credential(&provider, credential_id.as_deref());
                        }
                        return Ok(StepAttempt::Done(run));
                    }
                    StepAttempt::Retry(failure) => failure,
                };
                let retry_after_ms = failure.retry_after_ms;
                // Explicit `Retry-After` / `RetryInfo` server hints on 429 are bounded-retried
                // here by the single retry owner after `sleep_transport_backoff`, whereas
                // unhinted rate-limit failures rotate keys without blind loops.
                let transport_retryable = is_transport_retryable(&failure.error)
                    || (failure.kind == escape_llm::FailureKind::RateLimit
                        && retry_after_ms.is_some_and(|ms| ms <= 60_000));
                let error_text = failure.error.to_string();
                let more_keys = pos + 1 < active_len;
                let more_transport_rounds =
                    eligible.iter().any(|&ok| ok) && (transport_round + 1 < TRANSPORT_MAX_ATTEMPTS);
                if let Some(credential) = candidate.as_ref() {
                    let Some(kind) = key_failure_kind(&failure) else {
                        return Ok(StepAttempt::Retry(failure));
                    };
                    if !transport_retryable {
                        eligible[index] = false;
                    }
                    // Mark shared cooldown immediately whenever an alternate key
                    // can take over, or once a sole key exhausts its bounded retries.
                    // Deferring single-key transient 429/EOF cooldown across a 1s
                    // retry keeps sibling workers from hitting false `AllCooling`
                    // if the transient hiccup clears right away.
                    if total > 1 || !transport_retryable || !more_transport_rounds {
                        self.mark_key_failure(
                            &provider,
                            credential.credential_id.as_deref(),
                            kind,
                            round_now_ms,
                        )
                        .await;
                    }
                } else if !transport_retryable {
                    return Ok(StepAttempt::Retry(failure));
                }

                if !more_keys && (!transport_retryable || !more_transport_rounds) {
                    last = Some(failure);
                    break 'rounds;
                }

                *reuse = self
                    .prepare_retry_draft(session, turn, failure, transport_retryable)
                    .await?;

                if !more_keys && more_transport_rounds {
                    self.sleep_transport_backoff(
                        session,
                        &provider,
                        transport_round,
                        retry_after_ms,
                        &error_text,
                        cancel,
                    )
                    .await?;
                    continue 'rounds;
                }
            }
        }
        Ok(StepAttempt::Retry(last.expect(
            "a pool with at least one usable key yields a failure or a success",
        )))
    }

    /// Record a key-level failure and keep the durable primary pointer healthy.
    ///
    /// Only permanent key-level failures (`Auth`, `Quota`) rewrite the durable
    /// `credential.active` pointer in SQLite; transient `RateLimit`, `Transport`,
    /// and `EmptyResponse` failures stay in-memory in `KeyPool`.
    pub(in crate::turn) async fn mark_key_failure(
        &self,
        provider: &str,
        credential_id: Option<&str>,
        kind: escape_llm::FailureKind,
        now_ms: i64,
    ) {
        self.key_pool().mark(provider, credential_id, kind, now_ms);
        if !matches!(
            kind,
            escape_llm::FailureKind::Auth | escape_llm::FailureKind::Quota
        ) {
            return;
        }
        let Some(failed) = credential_id else {
            return;
        };
        let Ok(rows) = self.inner.config.store.credential_pool(provider).await else {
            return;
        };
        let Some(primary) = rows.first() else {
            return;
        };
        if primary.id != failed {
            return;
        }
        let Some(next) = rows.iter().find(|row| row.id != failed) else {
            return;
        };
        match self
            .inner
            .config
            .store
            .set_credential_primary(provider, &next.id)
            .await
        {
            Ok(true) => {}
            Ok(false) => tracing::debug!(
                provider,
                credential = %next.id,
                "rotation could not move the primary credential"
            ),
            Err(error) => tracing::warn!(
                %error,
                provider,
                credential = %next.id,
                "rotation could not move the primary credential"
            ),
        }
    }
}

/// Maximum serialized bytes allowed for all media base64 payloads replayed in
/// a single outbound HTTP request. Prevents historical screenshots/documents
/// from ballooning JSON bodies past gateway limits (e.g. Caddy/Go
/// `invalid_request_error: Could not read request body`).
const MAX_REPLAY_MEDIA_B64_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of image/document parts replayed in a single HTTP request.
const MAX_REPLAY_MEDIA_PARTS: usize = 8;

fn forwarded_provider_targets(
    setting: Option<&serde_json::Value>,
) -> Vec<(&'static str, &'static str)> {
    let Some(setting) = setting else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_name = |name: &str| match name.trim().to_ascii_lowercase().as_str() {
        "anthropic" if !out.iter().any(|(p, _)| *p == "anthropic") => {
            out.push(("anthropic", "x-anthropic-api-key"));
        }
        "openai" if !out.iter().any(|(p, _)| *p == "openai") => {
            out.push(("openai", "x-openai-api-key"));
        }
        _ => {}
    };
    match setting {
        serde_json::Value::Bool(true) => {
            push_name("anthropic");
            push_name("openai");
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if let Some(name) = item.as_str() {
                    push_name(name);
                }
            }
        }
        _ => {}
    }
    out
}

fn omitted_media_marker(part: &ContentPart, is_recent_tail: bool) -> Option<ContentPart> {
    let (media_type, b64_len, filename) = match part {
        ContentPart::Image { media_type, data } => (media_type.as_str(), data.len(), None),
        ContentPart::Document {
            media_type,
            data,
            filename,
        } => (
            media_type.as_str(),
            data.len(),
            filename
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty()),
        ),
        _ => return None,
    };
    let approx_bytes = b64_len * 3 / 4;
    let reason = if is_recent_tail && b64_len > MAX_REPLAY_MEDIA_B64_BYTES {
        "exceeds single-request media budget (8 MiB base64)"
    } else {
        "omitted earlier to fit request body limit"
    };
    let text = match filename {
        Some(name) => {
            format!("[omitted {media_type} attachment ({name}, {approx_bytes} bytes): {reason}]")
        }
        None => format!("[omitted {media_type} attachment ({approx_bytes} bytes): {reason}]"),
    };
    Some(ContentPart::text(text))
}

/// Cap historical base64 media replayed in outbound HTTP requests, keeping the
/// newest attachments that fit within [`MAX_REPLAY_MEDIA_PARTS`] and
/// [`MAX_REPLAY_MEDIA_B64_BYTES`]. Evicted parts are replaced with a concise
/// text marker so the conversation stays coherent without losing context.
pub(in crate::turn) fn cap_replay_media(messages: Vec<LlmMessage>) -> Vec<LlmMessage> {
    let mut total_parts = 0usize;
    let mut total_b64 = 0usize;
    for msg in &messages {
        for part in &msg.content {
            match part {
                ContentPart::Image { data, .. } | ContentPart::Document { data, .. } => {
                    total_parts += 1;
                    total_b64 = total_b64.saturating_add(data.len());
                }
                _ => {}
            }
        }
    }
    if total_parts <= MAX_REPLAY_MEDIA_PARTS && total_b64 <= MAX_REPLAY_MEDIA_B64_BYTES {
        return messages;
    }

    let mut kept_parts = 0usize;
    let mut kept_b64 = 0usize;
    let mut keep_flags: Vec<Vec<bool>> = messages
        .iter()
        .map(|msg| vec![true; msg.content.len()])
        .collect();
    for (mi, msg) in messages.iter().enumerate().rev() {
        for (pi, part) in msg.content.iter().enumerate().rev() {
            let len = match part {
                ContentPart::Image { data, .. } | ContentPart::Document { data, .. } => data.len(),
                _ => continue,
            };
            if kept_parts < MAX_REPLAY_MEDIA_PARTS
                && kept_b64.saturating_add(len) <= MAX_REPLAY_MEDIA_B64_BYTES
            {
                kept_parts += 1;
                kept_b64 = kept_b64.saturating_add(len);
            } else {
                keep_flags[mi][pi] = false;
            }
        }
    }

    let last_assistant_idx = messages
        .iter()
        .rposition(|m| m.role == escape_llm::Role::Assistant);
    let mut omitted_count = 0usize;
    let out: Vec<LlmMessage> = messages
        .into_iter()
        .enumerate()
        .zip(keep_flags)
        .map(|((mi, mut msg), flags)| {
            let is_recent_tail = last_assistant_idx.is_none_or(|idx| mi > idx);
            for (part, keep) in msg.content.iter_mut().zip(flags) {
                if !keep && let Some(replacement) = omitted_media_marker(part, is_recent_tail) {
                    omitted_count += 1;
                    *part = replacement;
                }
            }
            msg
        })
        .collect();
    if omitted_count > 0 {
        tracing::warn!(
            total_parts,
            total_b64,
            kept_parts,
            kept_b64,
            omitted_count,
            "trimmed media attachments to fit outbound HTTP request body budget"
        );
    }
    out
}

const MIN_PRUNABLE_READ_CHARS: usize = 512;

type ReadWindowKey = (String, Option<u64>, Option<u64>);

struct ReadOccurrence {
    msg_idx: usize,
    part_idx: usize,
    path: String,
    key: ReadWindowKey,
}

fn read_window_key(input: &serde_json::Value) -> Option<ReadWindowKey> {
    let path = input
        .get("path")
        .or_else(|| input.get("file_path"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())?;
    let offset = input.get("offset").and_then(serde_json::Value::as_u64);
    let limit = input.get("limit").and_then(serde_json::Value::as_u64);
    Some((path.to_owned(), offset, limit))
}

/// Losslessly replaces earlier duplicate `read` tool results for the exact same
/// `(path, offset, limit)` window with a concise pointer when a newer read of
/// the same window already appears later in the conversation.
///
/// Only non-error results larger than [`MIN_PRUNABLE_READ_CHARS`] are pruned,
/// and the newest read of each window is always kept verbatim.
pub(in crate::turn) fn prune_superseded_file_reads(
    mut messages: Vec<LlmMessage>,
) -> Vec<LlmMessage> {
    use std::collections::HashMap;

    let mut call_keys: HashMap<String, ReadWindowKey> = HashMap::new();
    let mut latest_result: HashMap<ReadWindowKey, usize> = HashMap::new();
    let mut occurrences: Vec<ReadOccurrence> = Vec::new();

    for (mi, msg) in messages.iter().enumerate() {
        for (pi, part) in msg.content.iter().enumerate() {
            match part {
                ContentPart::ToolCall { id, name, input }
                    if name == "read" || name == "view_file" =>
                {
                    if let Some(key) = read_window_key(input) {
                        call_keys.insert(id.clone(), key);
                    }
                }
                ContentPart::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    ..
                } if !*is_error && content.len() > MIN_PRUNABLE_READ_CHARS => {
                    if let Some(key) = call_keys.get(tool_call_id).cloned() {
                        let idx = occurrences.len();
                        latest_result.insert(key.clone(), idx);
                        occurrences.push(ReadOccurrence {
                            msg_idx: mi,
                            part_idx: pi,
                            path: key.0.clone(),
                            key,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    let mut pruned_count = 0usize;
    let mut saved_chars = 0usize;
    for (occ_idx, occ) in occurrences.into_iter().enumerate() {
        if latest_result.get(&occ.key).copied() == Some(occ_idx) {
            continue;
        }
        if let ContentPart::ToolResult { content, .. } =
            &mut messages[occ.msg_idx].content[occ.part_idx]
        {
            let original = content.len();
            saved_chars = saved_chars.saturating_add(original);
            *content = format!(
                "[superseded earlier read of `{}` ({original} chars): a newer read of this exact window appears later in this conversation]",
                occ.path
            );
            pruned_count += 1;
        }
    }
    if pruned_count > 0 {
        tracing::debug!(
            pruned_count,
            saved_chars,
            "pruned superseded duplicate file read results from outbound request"
        );
    }
    messages
}

/// Replace media parts whose input modality is unsupported by `model` with a
/// concise text marker so historical attachments (or lifted tool images after a
/// model switch) never poison subsequent requests.
pub(in crate::turn) fn downgrade_unsupported_modalities(
    model: &escape_llm::ResolvedModel,
    messages: Vec<LlmMessage>,
) -> Vec<LlmMessage> {
    let inputs = &model.model.capabilities.input;
    if inputs.is_empty() || escape_llm::model_supports_request_modalities(model, &messages) {
        return messages;
    }
    let has = |kind: &str| inputs.iter().any(|entry| entry.eq_ignore_ascii_case(kind));
    messages
        .into_iter()
        .map(|mut message| {
            for part in &mut message.content {
                let replacement = match part {
                    ContentPart::Image { media_type, .. } => {
                        let needed = media_type
                            .split('/')
                            .next()
                            .unwrap_or(media_type.as_str())
                            .to_ascii_lowercase();
                        let supported = match needed.as_str() {
                            "image" => has("image"),
                            "audio" => has("audio"),
                            "video" => has("video"),
                            _ => true,
                        };
                        (!supported).then(|| {
                            ContentPart::text(format!(
                                "[omitted {media_type} attachment: model does not support {needed} input]"
                            ))
                        })
                    }
                    ContentPart::Document {
                        media_type,
                        filename,
                        ..
                    } => {
                        let needed = if escape_llm::clean_mime(media_type) == "application/pdf" {
                            "pdf".to_owned()
                        } else {
                            media_type
                                .split('/')
                                .next()
                                .unwrap_or(media_type.as_str())
                                .to_ascii_lowercase()
                        };
                        let supported = match needed.as_str() {
                            "pdf" => has("pdf") || has("document"),
                            "image" => has("image"),
                            "audio" => has("audio"),
                            "video" => has("video"),
                            _ => true,
                        };
                        (!supported).then(|| {
                            match filename
                                .as_deref()
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                            {
                                Some(name) => ContentPart::text(format!(
                                    "[omitted {media_type} attachment ({name}): model does not support {needed} input]"
                                )),
                                None => ContentPart::text(format!(
                                    "[omitted {media_type} attachment: model does not support {needed} input]"
                                )),
                            }
                        })
                    }
                    ContentPart::Text { .. }
                    | ContentPart::ToolCall { .. }
                    | ContentPart::ToolResult { .. } => None,
                };
                if let Some(text_part) = replacement {
                    *part = text_part;
                }
            }
            message
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use escape_llm::{Catalog, Role};

    fn resolve_with_inputs(inputs: &[&str]) -> escape_llm::ResolvedModel {
        let snapshot = serde_json::json!({
            "test": {
                "id": "test",
                "name": "Test",
                "env": ["TEST_KEY"],
                "models": {
                    "m": {
                        "id": "m",
                        "type": "chat",
                        "name": "M",
                        "release_date": "2025-01-01",
                        "modalities": {"input": inputs, "output": ["text"]},
                        "capabilities": {"tools": {"supported": true}, "temperature": true},
                        "limit": {"context": 32000, "output": 4096},
                        "cost": {"text": {"input": {"price": 1}, "output": {"price": 1}}},
                        "api": {
                            "chat-completions": {
                                "base_url": "http://unused.invalid",
                                "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
                            }
                        }
                    }
                }
            }
        });
        let catalog = Catalog::from_snapshot(&snapshot.to_string()).expect("catalog");
        catalog.resolve("test/m").expect("model")
    }

    #[test]
    fn downgrade_unsupported_modalities_replaces_only_unsupported_parts() {
        let messages = vec![
            LlmMessage::new(
                Role::User,
                vec![
                    ContentPart::text("check these"),
                    ContentPart::image("image/png", "AAAA"),
                    ContentPart::document("application/pdf", "BBBB", Some("spec.pdf".to_owned())),
                ],
            ),
            LlmMessage::assistant("ok").with_reasoning("kept thought"),
        ];

        let text_only = resolve_with_inputs(&["text"]);
        let downgraded = downgrade_unsupported_modalities(&text_only, messages.clone());
        assert!(escape_llm::model_supports_request_modalities(
            &text_only,
            &downgraded
        ));
        assert_eq!(downgraded[0].content[0].as_text(), Some("check these"));
        assert_eq!(
            downgraded[0].content[1].as_text(),
            Some("[omitted image/png attachment: model does not support image input]")
        );
        assert_eq!(
            downgraded[0].content[2].as_text(),
            Some(
                "[omitted application/pdf attachment (spec.pdf): model does not support pdf input]"
            )
        );
        assert_eq!(downgraded[1].reasoning.as_deref(), Some("kept thought"));

        let vision_only = resolve_with_inputs(&["text", "image"]);
        let partial = downgrade_unsupported_modalities(&vision_only, messages);
        assert!(escape_llm::model_supports_request_modalities(
            &vision_only,
            &partial
        ));
        assert!(matches!(partial[0].content[1], ContentPart::Image { .. }));
        assert_eq!(
            partial[0].content[2].as_text(),
            Some(
                "[omitted application/pdf attachment (spec.pdf): model does not support pdf input]"
            )
        );
    }

    #[test]
    fn cap_replay_media_keeps_newest_within_count_and_byte_budgets() {
        // Test count cap: 10 small images -> newest 8 kept, oldest 2 omitted.
        let many: Vec<LlmMessage> = (0..10)
            .map(|i| {
                LlmMessage::new(
                    Role::User,
                    vec![
                        ContentPart::text(format!("msg-{i}")),
                        ContentPart::image("image/png", "AAAA"),
                    ],
                )
            })
            .collect();
        let capped = cap_replay_media(many);
        assert_eq!(capped.len(), 10);
        for (i, msg) in capped.iter().enumerate() {
            if i < 2 {
                assert!(
                    msg.content[1]
                        .as_text()
                        .is_some_and(|t| t.contains("omitted image/png attachment")),
                    "expected index {i} to be omitted"
                );
            } else {
                assert!(
                    matches!(msg.content[1], ContentPart::Image { .. }),
                    "expected index {i} to be kept"
                );
            }
        }

        // Test byte cap: 3 x 3.5 MiB images -> newest 2 fit (7 MiB <= 8 MiB), oldest omitted.
        let big = "A".repeat(3 * 1024 * 1024 + 512 * 1024);
        let heavy = vec![
            LlmMessage::new(
                Role::User,
                vec![ContentPart::image("image/png", big.clone())],
            ),
            LlmMessage::new(
                Role::User,
                vec![ContentPart::document(
                    "application/pdf",
                    big.clone(),
                    Some("report.pdf".to_owned()),
                )],
            ),
            LlmMessage::new(Role::User, vec![ContentPart::image("image/jpeg", big)]),
        ];
        let capped_heavy = cap_replay_media(heavy);
        assert!(
            capped_heavy[0].content[0]
                .as_text()
                .is_some_and(|t| t.contains("omitted image/png attachment"))
        );
        assert!(matches!(
            capped_heavy[1].content[0],
            ContentPart::Document { .. }
        ));
        assert!(matches!(
            capped_heavy[2].content[0],
            ContentPart::Image { .. }
        ));
    }

    #[test]
    fn prune_superseded_file_reads_replaces_only_older_duplicate_windows() {
        let body_a = "line A\n".repeat(120);
        let body_b = "line B\n".repeat(120);
        let body_c = "line C\n".repeat(120);
        let messages = vec![
            LlmMessage::new(
                Role::Assistant,
                vec![
                    ContentPart::ToolCall {
                        id: "c1".to_owned(),
                        name: "read".to_owned(),
                        input: serde_json::json!({"path": "src/lib.rs", "offset": 1, "limit": 50}),
                    },
                    ContentPart::ToolCall {
                        id: "c2".to_owned(),
                        name: "read".to_owned(),
                        input: serde_json::json!({"path": "src/lib.rs", "offset": 51, "limit": 50}),
                    },
                ],
            ),
            LlmMessage::new(
                Role::User,
                vec![
                    ContentPart::tool_result("c1", Some("read".to_owned()), body_a.clone(), false),
                    ContentPart::tool_result("c2", Some("read".to_owned()), body_b.clone(), false),
                ],
            ),
            LlmMessage::new(
                Role::Assistant,
                vec![ContentPart::ToolCall {
                    id: "c3".to_owned(),
                    name: "read".to_owned(),
                    input: serde_json::json!({"path": "src/lib.rs", "offset": 1, "limit": 50}),
                }],
            ),
            LlmMessage::new(
                Role::User,
                vec![ContentPart::tool_result(
                    "c3",
                    Some("read".to_owned()),
                    body_c.clone(),
                    false,
                )],
            ),
        ];

        let pruned = prune_superseded_file_reads(messages);
        match &pruned[1].content[0] {
            ContentPart::ToolResult { content, .. } => {
                assert!(content.starts_with("[superseded earlier read of `src/lib.rs`"));
            }
            other => panic!("expected tool result, got {other:?}"),
        }
        match &pruned[1].content[1] {
            ContentPart::ToolResult { content, .. } => assert_eq!(content, &body_b),
            other => panic!("expected tool result, got {other:?}"),
        }
        match &pruned[3].content[0] {
            ContentPart::ToolResult { content, .. } => assert_eq!(content, &body_c),
            other => panic!("expected tool result, got {other:?}"),
        }
    }

    #[test]
    fn forwarded_provider_targets_is_strictly_opt_in() {
        assert!(forwarded_provider_targets(None).is_empty());
        assert!(forwarded_provider_targets(Some(&serde_json::json!(false))).is_empty());
        assert_eq!(
            forwarded_provider_targets(Some(&serde_json::json!(true))),
            vec![
                ("anthropic", "x-anthropic-api-key"),
                ("openai", "x-openai-api-key")
            ]
        );
        assert_eq!(
            forwarded_provider_targets(Some(&serde_json::json!(["OpenAI", "unknown", "openai"]))),
            vec![("openai", "x-openai-api-key")]
        );
    }
}

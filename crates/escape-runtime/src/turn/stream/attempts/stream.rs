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

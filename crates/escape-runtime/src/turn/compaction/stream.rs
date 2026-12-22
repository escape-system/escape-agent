use std::sync::Arc;
use std::time::Duration;

use escape_llm::{LlmMessage, LlmOptions, LlmRequest};
use escape_types::MessageId;
use escape_types::payload::SessionCompactionDelta;
use futures_util::StreamExt;

use crate::runtime::{CancelToken, Runtime};

use super::prepare::{compaction_summary_instruction, is_compaction_retryable_error};
use super::shorten_messages_for_compaction_to_limit;
use super::types::{CompactionAttempt, CompactionOutcome, RecordPolicy, compaction_failure};

const COMPACTION_TRANSIENT_MAX_ATTEMPTS: usize = 3;
const COMPACTION_TRANSIENT_BACKOFF_MS: [u64; 2] = [500, 1_500];
const COMPACTION_MAX_RETRY_AFTER_MS: u64 = 10_000;

pub(super) fn compaction_transient_delay(
    error: &escape_llm::LlmError,
    attempt_idx: usize,
) -> Option<Duration> {
    if attempt_idx + 1 >= COMPACTION_TRANSIENT_MAX_ATTEMPTS {
        return None;
    }
    let retryable = match error {
        escape_llm::LlmError::Transport { .. } => true,
        escape_llm::LlmError::Http { status, .. } => {
            matches!(status, 408 | 425 | 429 | 502 | 503 | 504)
        }
        escape_llm::LlmError::Failure { kind, .. } => matches!(
            kind,
            escape_llm::FailureKind::Transport
                | escape_llm::FailureKind::RateLimit
                | escape_llm::FailureKind::EmptyResponse
        ),
        _ => false,
    };
    if !retryable {
        return None;
    }
    let base_ms = COMPACTION_TRANSIENT_BACKOFF_MS
        .get(attempt_idx)
        .copied()
        .unwrap_or(1_500);
    let hint_ms = error
        .retry_after_ms()
        .map_or(0, |ms| ms.min(COMPACTION_MAX_RETRY_AFTER_MS));
    Some(Duration::from_millis(base_ms.max(hint_ms)))
}

impl Runtime {
    /// Open the summary stream for one candidate, selecting exactly one key.
    ///
    /// A request that overflows the provider's context window is retried once on
    /// the SAME candidate with masked tool output and inline media: the model did
    /// not fail, the prompt was too large. Any other open failure is classified
    /// here and reported against the model AND the key, because it says the model
    /// could not serve the request at all. The selected key is returned on
    /// success so an in-band failure can still be recorded against it.
    pub(super) async fn open_compaction_stream(
        &self,
        attempt: &CompactionAttempt<'_>,
    ) -> Result<(escape_llm::LlmStream, Option<escape_llm::PoolKey>), Box<CompactionOutcome>> {
        let CompactionAttempt {
            session,
            turn,
            model,
            context: _,
            messages,
            system,
            cancel,
            input_id: _,
        } = *attempt;
        let preferred_key = (turn.model_ref.provider_id == model.provider.id)
            .then_some(turn.model_ref.credential_id.as_deref())
            .flatten();
        let mut request = LlmRequest {
            model: model.clone(),
            system: system.to_vec(),
            messages: messages.to_vec(),
            tools: turn.tools.clone(),
            options: LlmOptions {
                api_key: None,
                credential_id: preferred_key.map(ToOwned::to_owned),
                tool_choice: (!turn.tools.is_empty()).then(|| "none".to_owned()),
                cache_key: Some(session.to_owned()),
                ..LlmOptions::default()
            },
        };
        let hook_owns_pool = self
            .inner
            .config
            .client
            .hook()
            .is_some_and(|hook| hook.handles(&request));
        let pool = if hook_owns_pool {
            Vec::new()
        } else {
            match self
                .credential_pool_status_for(
                    &model.provider.id,
                    preferred_key,
                    escape_types::now_millis(),
                )
                .await
            {
                super::super::session::CredentialPoolStatus::Ready(keys) => keys,
                super::super::session::CredentialPoolStatus::Empty => Vec::new(),
                super::super::session::CredentialPoolStatus::AllCooling {
                    kind,
                    retry_after_ms,
                } => {
                    let error =
                        Runtime::all_cooling_llm_error(&model.provider.id, kind, retry_after_ms);
                    return Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                        error,
                        None,
                        RecordPolicy::KeyOnly,
                    ))));
                }
            }
        };
        let credential = pool.into_iter().next();
        let api_key = credential.as_ref().map(|entry| entry.secret().to_owned());
        request.options.api_key = api_key.clone();
        request.options.credential_id = credential
            .as_ref()
            .and_then(|entry| entry.credential_id.clone())
            .or_else(|| preferred_key.map(ToOwned::to_owned));
        let stream_result = self
            .stream_compaction_with_transient_retry(session, request, cancel)
            .await;
        let Some(stream_result) = stream_result else {
            return Err(Box::new(CompactionOutcome::Cancelled));
        };
        match stream_result {
            Ok(stream) => Ok((stream, credential)),
            Err(error)
                if matches!(error, escape_llm::LlmError::Http { status: 413, .. })
                    || is_compaction_retryable_error(&error.to_string()) =>
            {
                self.retry_compaction_overflow(attempt, api_key, credential)
                    .await
            }
            Err(error) => Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                Self::classify_compaction_open_error(&error),
                credential,
                RecordPolicy::ModelAndKey,
            )))),
        }
    }

    async fn stream_compaction_with_transient_retry(
        &self,
        session: &str,
        request: LlmRequest,
        cancel: &Arc<CancelToken>,
    ) -> Option<Result<escape_llm::LlmStream, escape_llm::LlmError>> {
        let mut attempt_idx = 0usize;
        loop {
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                result = self.inner.model.stream(request.clone()) => result,
            };
            match result {
                Ok(stream) => return Some(Ok(stream)),
                Err(error) => {
                    if let Some(delay) = compaction_transient_delay(&error, attempt_idx) {
                        attempt_idx += 1;
                        tracing::warn!(
                            session = %session,
                            attempt = attempt_idx,
                            delay_ms = delay.as_millis(),
                            %error,
                            "compaction stream hit transient error; retrying same model"
                        );
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => return None,
                            () = tokio::time::sleep(delay) => {}
                        }
                        continue;
                    }
                    return Some(Err(error));
                }
            }
        }
    }

    async fn retry_compaction_overflow(
        &self,
        attempt: &CompactionAttempt<'_>,
        api_key: Option<String>,
        credential: Option<escape_llm::PoolKey>,
    ) -> Result<(escape_llm::LlmStream, Option<escape_llm::PoolKey>), Box<CompactionOutcome>> {
        let CompactionAttempt {
            session,
            turn,
            model,
            context,
            messages,
            system,
            cancel,
            input_id: _,
        } = *attempt;
        let instr = messages.last().cloned().unwrap_or_else(|| {
            LlmMessage::user(compaction_summary_instruction(None, "overflow", 0, ""))
        });
        let instr_tokens = escape_llm::estimate_messages_tokens(std::slice::from_ref(&instr));
        let sys_tokens: u64 = system
            .iter()
            .map(|s| u64::try_from(s.len() / 4).unwrap_or(0))
            .sum();
        let max_input_tokens = if model.model.limit.context > 0 {
            (model.model.limit.context * 7 / 10)
                .saturating_sub(instr_tokens.saturating_add(sys_tokens))
                .max(2_048)
        } else {
            0
        };
        let shortened = shorten_messages_for_compaction_to_limit(context, max_input_tokens);
        let base_for_shedding = shortened.clone();
        let preferred_key = (turn.model_ref.provider_id == model.provider.id)
            .then(|| turn.model_ref.credential_id.clone())
            .flatten();
        let mut last_len = usize::MAX;
        for (idx, &remove_percent) in super::prepare::TOOL_SHED_PERCENTAGES.iter().enumerate() {
            let candidate = if idx == 0 {
                shortened.clone()
            } else {
                if !super::prepare::has_sheddable_tool_responses(&base_for_shedding) {
                    return Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                        escape_llm::LlmError::InvalidRequest {
                            message: "Failed to compact: context limit exceeded and there are no tool responses left to remove".to_owned(),
                        },
                        credential,
                        RecordPolicy::ModelAndKey,
                    ))));
                }
                let shed = super::prepare::shed_tool_responses_middle_out(
                    &base_for_shedding,
                    remove_percent,
                );
                if shed.len() >= last_len {
                    continue;
                }
                shed
            };
            last_len = candidate.len();
            let mut attempt_messages = candidate;
            attempt_messages.push(instr.clone());
            let retry = LlmRequest {
                model: model.clone(),
                system: system.to_vec(),
                messages: attempt_messages,
                tools: turn.tools.clone(),
                options: LlmOptions {
                    api_key: api_key.clone(),
                    credential_id: credential
                        .as_ref()
                        .and_then(|entry| entry.credential_id.clone())
                        .or_else(|| preferred_key.clone()),
                    tool_choice: (!turn.tools.is_empty()).then(|| "none".to_owned()),
                    cache_key: Some(session.to_owned()),
                    ..LlmOptions::default()
                },
            };
            let retry_result = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                result = self.inner.model.stream(retry) => Some(result),
            };
            match retry_result {
                Some(Ok(stream)) => return Ok((stream, credential)),
                Some(Err(error))
                    if matches!(error, escape_llm::LlmError::Http { status: 413, .. })
                        || is_compaction_retryable_error(&error.to_string()) =>
                {
                    if idx + 1 >= super::prepare::TOOL_SHED_PERCENTAGES.len() {
                        return Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                            Self::classify_compaction_open_error(&error),
                            credential,
                            RecordPolicy::ModelAndKey,
                        ))));
                    }
                }
                Some(Err(error)) => {
                    return Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                        Self::classify_compaction_open_error(&error),
                        credential,
                        RecordPolicy::ModelAndKey,
                    ))));
                }
                None => return Err(Box::new(CompactionOutcome::Cancelled)),
            }
        }
        Err(Box::new(CompactionOutcome::Failed(compaction_failure(
            escape_llm::LlmError::InvalidRequest {
                message: "Failed to compact: context limit exceeded even after removing all tool responses".to_owned(),
            },
            credential,
            RecordPolicy::ModelAndKey,
        ))))
    }

    fn classify_compaction_open_error(error: &escape_llm::LlmError) -> escape_llm::LlmError {
        match error {
            escape_llm::LlmError::Provider { message } => {
                super::super::stream::classified_provider_error(message)
            }
            escape_llm::LlmError::Failure { kind, message } => escape_llm::LlmError::Failure {
                kind: *kind,
                message: message.clone(),
            },
            other => escape_llm::LlmError::Provider {
                message: other.to_string(),
            },
        }
    }

    /// Record a key-level compaction failure so the next turn skips that key.
    /// Compaction keeps the single-request shape (it reuses one shortened
    /// prompt), so it never rotates mid-attempt: a `Quota`/`Auth`/`RateLimit`
    /// failure only cools the key inside [`escape_llm::KeyPool`]. The durable primary
    /// pointer is left alone here — a turn step owns that decision
    /// (`Runtime::mark_key_failure`) so a compaction never rewrites credential
    /// order on its own.
    pub(super) fn mark_compaction_key(
        &self,
        provider: &str,
        credential: Option<&escape_llm::PoolKey>,
        error: &escape_llm::LlmError,
    ) {
        let Some(credential) = credential else {
            return;
        };
        let kind = match error {
            escape_llm::LlmError::Failure { kind, .. } => *kind,
            escape_llm::LlmError::Http { status, .. } => match status {
                401..=403 => escape_llm::FailureKind::Auth,
                429 => escape_llm::FailureKind::RateLimit,
                _ => return,
            },
            _ => return,
        };
        self.key_pool().mark(
            provider,
            credential.credential_id.as_deref(),
            kind,
            escape_types::now_millis(),
        );
    }
}

/// Read one summary stream to completion.
///
/// A stream that ends without text is [`CompactionOutcome::Empty`]; an in-band
/// provider frame is classified and recorded against the KEY only, because the
/// request was accepted and the model itself may still be fine.
pub(super) async fn read_compaction_summary(
    runtime: &Runtime,
    stream: escape_llm::LlmStream,
    session: &str,
    directory: &str,
    input_id: &MessageId,
    cancel: &Arc<CancelToken>,
    credential: Option<escape_llm::PoolKey>,
) -> CompactionOutcome {
    read_compaction_summary_with_deltas(
        runtime, stream, session, directory, input_id, cancel, credential, true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn read_compaction_summary_with_deltas(
    runtime: &Runtime,
    mut stream: escape_llm::LlmStream,
    session: &str,
    directory: &str,
    input_id: &MessageId,
    cancel: &Arc<CancelToken>,
    credential: Option<escape_llm::PoolKey>,
    emit_deltas: bool,
) -> CompactionOutcome {
    let mut summary = String::new();
    let mut usage = None;
    let mut finish = None;
    let mut failure = None;
    loop {
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => return CompactionOutcome::Cancelled,
            event = stream.next() => event,
        };
        let Some(event) = event else {
            break;
        };
        match event {
            escape_llm::LlmEvent::TextDelta { delta } => {
                runtime.note_progress_from(session, None, "compaction");
                summary.push_str(&delta);
                if emit_deltas {
                    emit_compaction_delta(runtime, session, directory, input_id, &delta).await;
                }
            }
            escape_llm::LlmEvent::ReasoningDelta { delta } => {
                runtime.note_progress_from(session, None, "compaction");
                // Reasoning streams are progress too: forward them as ephemeral deltas so
                // slow reasoning compactions are visibly alive instead of appearing stalled.
                if emit_deltas {
                    emit_compaction_delta(runtime, session, directory, input_id, &delta).await;
                }
            }
            escape_llm::LlmEvent::TextEnd { text } => {
                runtime.note_progress_from(session, None, "compaction");
                summary = text;
            }
            escape_llm::LlmEvent::Finish {
                reason,
                usage: finish_usage,
            } => {
                finish = Some(super::super::types::finish_reason(&reason));
                usage = Some(finish_usage);
            }
            escape_llm::LlmEvent::ProviderError { message } => {
                failure = Some(message);
                break;
            }
            _ => {}
        }
    }
    if let Some(message) = failure {
        let error = super::super::stream::classified_provider_error(&message);
        // An in-band quota/auth frame on the summary request still costs the
        // key: record it so the next turn rotates away from it.
        return CompactionOutcome::Failed(compaction_failure(
            error,
            credential,
            RecordPolicy::KeyOnly,
        ));
    }
    if finish == Some(escape_types::message::FinishReason::Length) {
        return CompactionOutcome::Truncated { usage };
    }
    if summary.trim().is_empty() {
        return CompactionOutcome::Empty;
    }
    CompactionOutcome::Produced { summary, usage }
}

async fn emit_compaction_delta(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    input_id: &MessageId,
    delta: &str,
) {
    if delta.is_empty() {
        return;
    }
    if let Err(error) = runtime
        .emit(
            session,
            directory,
            SessionCompactionDelta {
                session_id: Runtime::session_id(session),
                input_id: Some(input_id.clone()),
                text: delta.to_owned(),
            },
        )
        .await
    {
        tracing::warn!(
            session = %session,
            error = %error,
            "could not publish session.compaction.delta"
        );
    }
}

use std::sync::Arc;

use escape_llm::{LlmOptions, LlmRequest};
use escape_store::NewMessage;
use escape_types::message::StructuredError;
use escape_types::payload::{SessionRequestEnvelope, SessionStepStarted, SessionStepStreamEnded};
use escape_types::{MessageId, ModelRef};
use futures_util::StreamExt;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::assistant::AssistantState;
use super::super::request_envelope::RequestEnvelopeSeed;
use super::super::tools::EagerToolBatch;
use super::super::types::{ResolvedTurn, StepAttempt, StepRun, StreamFailure};
use super::retry::{classified_provider_error, classify_llm_error};

async fn recv_eager_progress(
    eager: &mut Option<EagerToolBatch>,
) -> Option<(usize, String, serde_json::Map<String, serde_json::Value>)> {
    match eager.as_mut() {
        Some(batch) => batch.recv_progress().await,
        None => std::future::pending().await,
    }
}

impl Runtime {
    /// One request attempt. A classifiable failure is returned to the caller
    /// instead of being recorded, so [`Runtime::stream_step`] can decide whether
    /// the chain advances; every other failure keeps the historical
    /// fail-then-error behavior.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) async fn stream_once(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        model_ref: &ModelRef,
        base_request: &LlmRequest,
        cancel: &Arc<CancelToken>,
        reuse: Option<AssistantState>,
        api_key: Option<String>,
        credential_id: Option<String>,
        envelope: RequestEnvelopeSeed,
    ) -> Result<StepAttempt, RuntimeError> {
        let created = escape_types::now_millis();
        // Record the actual credential selected for this attempt on the
        // assistant message so per-key usage rollups track key rotation too.
        let effective_model = ModelRef {
            credential_id: credential_id
                .clone()
                .or_else(|| model_ref.credential_id.clone()),
            ..model_ref.clone()
        };
        // Nothing streamed on the previous attempt: the row is rewritten for
        // the new model instead of appending a second assistant message.
        let mut state = if let Some(mut state) = reuse {
            state.model = effective_model.clone();
            self.persist_assistant(session, &state).await?;
            state
        } else {
            let state = AssistantState::new(
                MessageId::new(),
                turn.agent_id.clone(),
                effective_model.clone(),
                created,
            );
            self.inner
                .config
                .store
                .append_message(NewMessage {
                    id: state.id.as_str().to_owned(),
                    session_id: session.to_owned(),
                    kind: "assistant".to_owned(),
                    data: state.data(),
                    time_created: created,
                })
                .await?;
            self.emit(
                session,
                &turn.directory,
                SessionStepStarted {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: state.id.clone(),
                    agent: turn.agent_id.clone(),
                    model: effective_model,
                    snapshot: None,
                    started: created,
                },
            )
            .await?;
            // The row (and its `session.step.started`) is committed and the
            // exact request is fully materialised. Record it before the first
            // byte is requested, so a crash mid-stream still leaves the request
            // recoverable from the log. `emit` appends durably before
            // publishing. One envelope per assistant row: a key rotation reuses
            // this row, so it does not record a second one.
            self.emit(
                session,
                &turn.directory,
                SessionRequestEnvelope {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: state.id.clone(),
                    step: envelope.step,
                    provider: base_request.model.provider.id.clone(),
                    model: base_request.model.model.id.clone(),
                    tools: base_request
                        .tools
                        .iter()
                        .map(|tool| tool.name.clone())
                        .collect(),
                    system_digest: escape_types::payload::digest_sequence(
                        base_request.system.iter().map(String::as_str),
                    ),
                    base_messages: envelope.base_messages,
                    base_digest: envelope.base_digest,
                    injections: envelope.injections,
                    created: escape_types::now_millis(),
                },
            )
            .await?;
            state
        };
        let id = state.id.clone();

        let request = LlmRequest {
            options: LlmOptions {
                api_key,
                credential_id: credential_id.or_else(|| base_request.options.credential_id.clone()),
                ..base_request.options.clone()
            },
            ..base_request.clone()
        };

        let stream_result = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            result = self.inner.model.stream(request) => Some(result),
        };
        self.note_progress_from(session, None, "step");
        let Some(stream_result) = stream_result else {
            self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                .await;
            return Err(RuntimeError::Cancelled);
        };
        let mut stream = match stream_result {
            Ok(stream) => stream,
            Err(error) => {
                let retry_after_ms = error.retry_after_ms();
                // Classify all pre-stream provider/transport/timeout/HTTP errors
                // uniformly so fallback/rotation recovers reliably.
                let error = classify_llm_error(error);
                // Copy the class out before moving `error`: `FailureKind` is
                // `Copy`, so the borrow ends with the `if let` arm.
                if let escape_llm::LlmError::Failure { kind, .. } = &error {
                    let kind = *kind;
                    // Nothing reached the provider surface yet, so the row is
                    // still reusable for the next candidate.
                    return Ok(StepAttempt::Retry(StreamFailure {
                        error,
                        state,
                        kind,
                        retry_after_ms,
                        reusable: true,
                    }));
                }
                let runtime_error = RuntimeError::Llm(error);
                self.fail_step(session, turn, state, runtime_error.structured(), None, 0.0)
                    .await?;
                return Err(runtime_error);
            }
        };
        let mut calls = Vec::new();
        let mut provider_error = None;
        let mut eager: Option<EagerToolBatch> = None;
        let mut prewarm_started = false;
        loop {
            let event = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if let Some(mut batch) = eager.take() {
                        batch.abort_only(self, &calls, cancel.reason()).await;
                    }
                    self.clear_subagent_prewarm(session);
                    self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                        .await;
                    return Err(RuntimeError::Cancelled);
                }
                Some((p_index, p_call_id, p_meta)) = recv_eager_progress(&mut eager) => {
                    self.apply_tool_progress(session, turn, &mut state, p_index, p_call_id, p_meta)
                        .await?;
                    continue;
                }
                event = stream.next() => event,
            };
            let Some(event) = event else {
                break;
            };
            match event {
                escape_llm::LlmEvent::StepStart => {}
                escape_llm::LlmEvent::TextStart => {
                    self.handle_text_start(session, turn, &id, &mut state)
                        .await?;
                }
                escape_llm::LlmEvent::TextDelta { delta } => {
                    self.handle_text_delta(session, turn, &id, &mut state, delta)
                        .await?;
                }
                escape_llm::LlmEvent::TextEnd { text } => {
                    self.handle_text_end(session, turn, &id, &mut state, text)
                        .await?;
                }
                escape_llm::LlmEvent::ReasoningDelta { delta } => {
                    self.handle_reasoning_delta(session, turn, &id, &mut state, delta)
                        .await?;
                }
                escape_llm::LlmEvent::ToolInputStart { id: call_id, name } => {
                    self.handle_tool_input_start(
                        session,
                        turn,
                        &id,
                        &mut state,
                        base_request,
                        call_id,
                        name,
                        &mut prewarm_started,
                    )
                    .await?;
                }
                escape_llm::LlmEvent::ToolInputDelta { id: call_id, delta } => {
                    self.handle_tool_input_delta(
                        session,
                        turn,
                        &id,
                        &mut state,
                        base_request,
                        call_id,
                        delta,
                    )
                    .await?;
                }
                escape_llm::LlmEvent::ToolInputEnd { id: call_id, text } => {
                    self.handle_tool_input_end(
                        session,
                        turn,
                        &id,
                        &mut state,
                        base_request,
                        call_id,
                        text,
                    )
                    .await?;
                }
                escape_llm::LlmEvent::ToolCall {
                    id: call_id,
                    name,
                    input,
                } => {
                    self.handle_tool_call(
                        session,
                        turn,
                        &id,
                        &mut state,
                        base_request,
                        call_id,
                        name,
                        input,
                        &mut calls,
                        &mut eager,
                        &mut prewarm_started,
                        cancel,
                    )
                    .await?;
                }
                escape_llm::LlmEvent::ResponseMeta {
                    served_model,
                    trace_id,
                } => {
                    if let Some(model) = served_model.filter(|s| !s.is_empty()) {
                        state.served_model = Some(model);
                    }
                    if let Some(trace) = trace_id.filter(|s| !s.is_empty()) {
                        state.trace_id = Some(trace);
                    }
                }
                escape_llm::LlmEvent::Finish { reason, usage } => {
                    self.handle_finish(session, turn, &mut state, base_request, reason, &usage)
                        .await?;
                }
                escape_llm::LlmEvent::ProviderError { message } => {
                    provider_error = Some(message);
                    break;
                }
            }
        }

        self.close_reasoning(session, turn, &mut state).await?;
        self.close_text(session, turn, &mut state).await?;
        if let Some(message) = provider_error {
            if let Some(mut batch) = eager.take() {
                batch
                    .abort_only(self, &calls, escape_types::InterruptReason::Shutdown)
                    .await;
            }
            self.clear_subagent_prewarm(session);
            // A classifiable in-band provider/transport error advances the model
            // chain instead of killing the step. If zero output was streamed
            // yet, the assistant row stays reusable (`reusable == true`).
            let error = classified_provider_error(&message);
            if let escape_llm::LlmError::Failure { kind, .. } = &error {
                let kind = *kind;
                let reusable = !state.has_visible_output();
                return Ok(StepAttempt::Retry(StreamFailure {
                    error,
                    state,
                    kind,
                    retry_after_ms: None,
                    reusable,
                }));
            }
            let error = StructuredError::new("ProviderError", message.clone());
            let tokens = state.tokens.clone().unwrap_or_default();
            let cost = state.cost.unwrap_or(0.0);
            self.fail_step(session, turn, state, error, Some(tokens), cost)
                .await?;
            return Err(RuntimeError::Llm(classified_provider_error(&message)));
        }
        if cancel.is_cancelled() {
            if let Some(mut batch) = eager.take() {
                batch.abort_only(self, &calls, cancel.reason()).await;
            }
            self.clear_subagent_prewarm(session);
            self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                .await;
            return Err(RuntimeError::Cancelled);
        }
        if state.finish.is_none() {
            if let Some(mut batch) = eager.take() {
                batch
                    .abort_only(self, &calls, escape_types::InterruptReason::Shutdown)
                    .await;
            }
            self.clear_subagent_prewarm(session);
            let message = "stream closed before finish event";
            let error = classified_provider_error(message);
            if let escape_llm::LlmError::Failure { kind, .. } = &error {
                let kind = *kind;
                let reusable = !state.has_visible_output();
                return Ok(StepAttempt::Retry(StreamFailure {
                    error,
                    state,
                    kind,
                    retry_after_ms: None,
                    reusable,
                }));
            }
            let structured = StructuredError::new("ProviderError", message.to_owned());
            let tokens = state.tokens.clone().unwrap_or_default();
            let cost = state.cost.unwrap_or(0.0);
            self.fail_step(session, turn, state, structured, Some(tokens), cost)
                .await?;
            return Err(RuntimeError::Llm(error));
        }
        if let Some(batch) = &mut eager {
            for (p_index, p_call_id, p_meta) in batch.drain_progress() {
                self.apply_tool_progress(session, turn, &mut state, p_index, p_call_id, p_meta)
                    .await?;
            }
        }
        if calls.is_empty() && prewarm_started {
            self.clear_subagent_prewarm(session);
        }
        // The provider stream is closed before any tool executes. Persist the
        // boundary first, then publish it, so decode speed (streamEnded -
        // streamed) never gets mixed with tool wall time (completed - streamEnded).
        let stream_ended = escape_types::now_millis();
        state.stream_ended = Some(stream_ended);
        self.persist_assistant(session, &state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepStreamEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                stream_ended,
            },
        )
        .await?;
        Ok(StepAttempt::Done(StepRun {
            tokens: state.tokens.clone().unwrap_or_default(),
            cost: state.cost.unwrap_or(0.0),
            state,
            calls,
            eager,
        }))
    }
}

use escape_types::Tokens;
use escape_types::message::{AssistantPart, FinishReason, StructuredError, ToolState};
use escape_types::payload::{
    SessionStepEnded, SessionStepFailed, SessionStepStreamed, SessionTextEnded, SessionToolFailed,
};

use crate::runtime::{Runtime, RuntimeError};

use super::super::assistant::{AssistantState, ordinal_u32};
use super::super::types::{ResolvedTurn, StepRun};

impl Runtime {
    pub(in crate::turn) async fn persist_assistant(
        &self,
        session: &str,
        state: &AssistantState,
    ) -> Result<(), RuntimeError> {
        self.inner
            .config
            .store
            .update_message(session, state.id.as_str(), state.data())
            .await?;
        Ok(())
    }

    pub(in crate::turn) async fn fail_step(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        mut state: AssistantState,
        error: StructuredError,
        tokens: Option<Tokens>,
        cost: f64,
    ) -> Result<(), RuntimeError> {
        let now = escape_types::now_millis();
        let cost = escape_types::serde_helpers::finite_f64(cost);
        let aborted_tool_err = StructuredError::new(
            "ToolAbortedError",
            "Tool execution did not complete before step failed.",
        );
        let mut failed_tools = Vec::new();
        for part in &mut state.content {
            let AssistantPart::Tool(tool) = part else {
                continue;
            };
            if matches!(
                tool.state,
                ToolState::Streaming { .. } | ToolState::Running { .. }
            ) {
                let already_ran = matches!(&tool.state, ToolState::Running { .. })
                    && (tool.executed == Some(true) || tool.time.ran.is_some());
                let input = match &tool.state {
                    ToolState::Running { input, .. } => input.clone(),
                    _ => serde_json::Map::new(),
                };
                tool.state = ToolState::Error {
                    input,
                    error: aborted_tool_err.clone(),
                    content: None,
                    metadata: None,
                };
                tool.executed = Some(already_ran);
                tool.time.completed = Some(now);
                failed_tools.push((tool.id.clone(), already_ran));
            }
        }
        state.error = Some(error.clone());
        state.finish = Some(FinishReason::Error);
        state.completed = Some(now);
        state.tokens = tokens.clone();
        state.cost = Some(cost);
        self.persist_assistant(session, &state).await?;
        for (tool_id, executed) in failed_tools {
            self.emit(
                session,
                &turn.directory,
                SessionToolFailed {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: state.id.clone(),
                    id: tool_id,
                    error: aborted_tool_err.clone(),
                    content: None,
                    metadata: None,
                    executed,
                    native: None,
                },
            )
            .await?;
        }
        self.emit(
            session,
            &turn.directory,
            SessionStepFailed {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                error,
                finish: Some(FinishReason::Error),
                raw_finish: state.raw_finish.clone(),
                native: state.native(),
                cost: Some(cost),
                tokens,
                snapshot: None,
                files: None,
            },
        )
        .await?;
        Ok(())
    }

    /// Publishes the durable `session.step.streamed` for this row.
    ///
    /// The event reports that the step produced model output, and its evidence is
    /// the `time.streamed` stamp on the assistant row. A durable event must never
    /// describe uncommitted state, so the stamp is persisted *first* and the
    /// event only goes out once that write succeeded. Nothing is reordered on the
    /// wire: the caller emits `session.text.started`/`session.text.delta`/… after
    /// this returns, exactly as before.
    pub(in crate::turn) async fn mark_streamed(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
    ) -> Result<(), RuntimeError> {
        if state.streamed.is_some() {
            return Ok(());
        }
        state.streamed = Some(escape_types::now_millis());
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepStreamed {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
            },
        )
        .await
    }

    pub(in crate::turn) async fn close_text(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
    ) -> Result<(), RuntimeError> {
        let Some((index, text)) = state.close_text() else {
            return Ok(());
        };
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionTextEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                ordinal: ordinal_u32(index),
                text,
                native: None,
            },
        )
        .await
    }

    pub(in crate::turn) async fn close_reasoning(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
    ) -> Result<(), RuntimeError> {
        let Some((index, text)) = state.close_reasoning() else {
            return Ok(());
        };
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            escape_types::payload::SessionReasoningEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                ordinal: ordinal_u32(index),
                text,
                native: None,
            },
        )
        .await
    }

    pub(in crate::turn) async fn finish_step(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        step: &mut StepRun,
    ) -> Result<(), RuntimeError> {
        step.state.completed = Some(escape_types::now_millis());
        step.state.finish.get_or_insert(FinishReason::Unknown);
        let tokens = step
            .state
            .tokens
            .clone()
            .unwrap_or_else(|| step.tokens.clone());
        step.state.tokens = Some(tokens.clone());
        let cost = escape_types::serde_helpers::finite_f64(step.state.cost.unwrap_or(step.cost));
        step.state.cost = Some(cost);

        let duration_ms = step
            .state
            .completed
            .unwrap_or_default()
            .saturating_sub(step.state.created);
        let prompt_total = tokens.input.saturating_add(tokens.cache.read);
        let cache_hit_pct = if prompt_total > 0 {
            (tokens.cache.read.saturating_mul(100)) / prompt_total
        } else {
            0
        };
        let finish_str = match step.state.finish {
            Some(FinishReason::Stop) => "stop",
            Some(FinishReason::Length) => "length",
            Some(FinishReason::ToolCalls) => "tool-calls",
            Some(FinishReason::ContentFilter) => "content-filter",
            Some(FinishReason::Error) => "error",
            Some(FinishReason::Unknown) | None => "unknown",
        };
        // Payload-free OTel GenAI Semantic Conventions telemetry (`gen_ai.*`).
        tracing::info!(
            "gen_ai.system" = %turn.model_ref.provider_id,
            "gen_ai.operation.name" = "chat",
            "gen_ai.request.model" = %turn.model_ref.id,
            "gen_ai.response.model" = step.state.served_model.as_deref().unwrap_or(""),
            "fireworks.trace_id" = step.state.trace_id.as_deref().unwrap_or(""),
            "gen_ai.response.finish_reasons" = %finish_str,
            "gen_ai.usage.input_tokens" = tokens.input,
            "gen_ai.usage.output_tokens" = tokens.output,
            "gen_ai.usage.cache_read.input_tokens" = tokens.cache.read,
            "gen_ai.usage.reasoning_tokens" = tokens.reasoning,
            "gen_ai.client.operation.duration_ms" = duration_ms,
            "gen_ai.usage.cost_usd" = cost,
            cache_hit_pct,
            session = %session,
            "gen_ai.chat.completed"
        );
        let cred_slot = step
            .state
            .model
            .credential_id
            .as_deref()
            .or(turn.model_ref.credential_id.as_deref())
            .unwrap_or("default");
        self.inner.config.client.0.rate_limiter().record_spend(
            &turn.model_ref.provider_id,
            cred_slot,
            cost,
        );

        self.persist_assistant(session, &step.state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: step.state.id.clone(),
                finish: step.state.finish.unwrap_or(FinishReason::Unknown),
                raw_finish: step.state.raw_finish.clone(),
                native: step.state.native(),
                cost,
                tokens,
                snapshot: None,
                files: None,
            },
        )
        .await
    }
}

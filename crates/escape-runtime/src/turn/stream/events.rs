use std::sync::Arc;

use escape_llm::{LlmRequest, Usage};
use escape_types::MessageId;
use escape_types::message::{AssistantPart, ToolState};
use escape_types::payload::{
    SessionTextDelta, SessionTextEnded, SessionTextStarted, SessionToolCalled,
    SessionToolInputDelta, SessionToolInputEnded, SessionToolInputStarted, SessionUsageUpdated,
};

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::assistant::{AssistantState, ordinal_u32};
use super::super::tools::{EagerToolBatch, strip_expectation_with_schema};
use super::super::types::{PendingToolCall, ResolvedTurn, finish_reason, tokens_from_usage};

/// `true` when `base_request` is the tool-less final call of a step budget.
///
/// The turn loop expresses a final call by setting `tool_choice: "none"` on the
/// request it hands down (see `run_steps`), so the request itself is the single
/// source of truth for the mode — there is no second, driftable parameter.
fn final_call(base_request: &LlmRequest) -> bool {
    base_request.options.tool_choice.as_deref() == Some("none")
}

impl Runtime {
    pub(super) async fn handle_text_start(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        self.close_reasoning(session, turn, state).await?;
        self.mark_streamed(session, turn, state).await?;
        let (ordinal, created_part) = state.ensure_text();
        if created_part {
            self.emit(
                session,
                &turn.directory,
                SessionTextStarted {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id.clone(),
                    ordinal: ordinal_u32(ordinal),
                },
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn handle_text_delta(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        delta: String,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        self.mark_streamed(session, turn, state).await?;
        let (ordinal, created_part) = state.ensure_text();
        if created_part {
            self.emit(
                session,
                &turn.directory,
                SessionTextStarted {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id.clone(),
                    ordinal: ordinal_u32(ordinal),
                },
            )
            .await?;
        }
        state.append_text(&delta);
        self.emit(
            session,
            &turn.directory,
            SessionTextDelta {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                ordinal: ordinal_u32(ordinal),
                delta,
            },
        )
        .await?;
        Ok(())
    }

    pub(super) async fn handle_text_end(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        text: String,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        self.mark_streamed(session, turn, state).await?;
        let (ordinal, created_part) = state.ensure_text();
        if created_part {
            self.emit(
                session,
                &turn.directory,
                SessionTextStarted {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id.clone(),
                    ordinal: ordinal_u32(ordinal),
                },
            )
            .await?;
        }
        if let Some(AssistantPart::Text(part)) = state.content.get_mut(ordinal) {
            part.text.clone_from(&text);
        }
        state.open_text = None;
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionTextEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                ordinal: ordinal_u32(ordinal),
                text,
                native: None,
            },
        )
        .await?;
        Ok(())
    }

    pub(super) async fn handle_reasoning_delta(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        delta: String,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        self.mark_streamed(session, turn, state).await?;
        let (ordinal, created_part) = state.ensure_reasoning();
        if created_part {
            self.emit(
                session,
                &turn.directory,
                escape_types::payload::SessionReasoningStarted {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id.clone(),
                    ordinal: ordinal_u32(ordinal),
                    native: None,
                },
            )
            .await?;
        }
        state.append_reasoning(&delta);
        self.emit(
            session,
            &turn.directory,
            escape_types::payload::SessionReasoningDelta {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                ordinal: ordinal_u32(ordinal),
                delta,
            },
        )
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_tool_input_start(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        base_request: &LlmRequest,
        call_id: String,
        name: String,
        prewarm_started: &mut bool,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        if final_call(base_request) {
            return Ok(());
        }
        if name == "subagent" && !*prewarm_started {
            *prewarm_started = true;
            self.prewarm_subagent_caller(session);
        }
        self.close_reasoning(session, turn, state).await?;
        self.mark_streamed(session, turn, state).await?;
        state.ensure_tool(&call_id, &name);
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionToolInputStarted {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                id: call_id,
                name,
            },
        )
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_tool_input_delta(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        base_request: &LlmRequest,
        call_id: String,
        delta: String,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        if final_call(base_request) {
            return Ok(());
        }
        self.mark_streamed(session, turn, state).await?;
        state.append_tool_input(&call_id, &delta);
        self.emit(
            session,
            &turn.directory,
            SessionToolInputDelta {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                id: call_id,
                delta,
            },
        )
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_tool_input_end(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        base_request: &LlmRequest,
        call_id: String,
        text: String,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        if final_call(base_request) {
            return Ok(());
        }
        state.set_tool_streamed(&call_id, text.clone());
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionToolInputEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                id: call_id,
                text,
            },
        )
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_tool_call(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        id: &MessageId,
        state: &mut AssistantState,
        base_request: &LlmRequest,
        call_id: String,
        name: String,
        input: serde_json::Value,
        calls: &mut Vec<PendingToolCall>,
        eager: &mut Option<EagerToolBatch>,
        prewarm_started: &mut bool,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        if final_call(base_request) {
            return Ok(());
        }
        self.close_reasoning(session, turn, state).await?;
        self.mark_streamed(session, turn, state).await?;
        let created_tool = state.tool_index(&call_id).is_none();
        let index = state.ensure_tool(&call_id, &name);
        let schema = turn.registry.get(&name).map(|tool| tool.schema());
        let (clean, expectation, invalid) =
            strip_expectation_with_schema(&name, schema.as_ref(), input);
        if created_tool {
            let input_text = serde_json::to_string(&clean).unwrap_or_else(|_| "{}".to_owned());
            self.emit(
                session,
                &turn.directory,
                SessionToolInputStarted {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id.clone(),
                    id: call_id.clone(),
                    name: name.clone(),
                },
            )
            .await?;
            self.emit(
                session,
                &turn.directory,
                SessionToolInputEnded {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id.clone(),
                    id: call_id.clone(),
                    text: input_text,
                },
            )
            .await?;
        }
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            tool.name.clone_from(&name);
            tool.state = ToolState::Running {
                input: clean.clone(),
                metadata: None,
            };
            tool.executed = Some(false);
        }
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionToolCalled {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                id: call_id.clone(),
                input: clean.clone(),
                executed: false,
                native: None,
            },
        )
        .await?;
        calls.push(PendingToolCall {
            index,
            id: call_id,
            name,
            input: clean,
            expectation,
            invalid,
        });
        if let Some(last_call) = calls.last()
            && last_call.name == "subagent"
            && last_call.invalid.is_none()
        {
            if !*prewarm_started {
                *prewarm_started = true;
                self.prewarm_subagent_caller(session);
            }
            if eager.is_none() {
                match EagerToolBatch::new(self, session, cancel).await {
                    Ok(batch) => *eager = Some(batch),
                    Err(error) => {
                        tracing::debug!(session = %session, %error, "eager subagent init skipped");
                    }
                }
            }
            if let Some(batch) = eager.as_mut() {
                batch.try_spawn_subagent(self, turn, id, last_call);
            }
        }
        Ok(())
    }

    pub(super) async fn handle_finish(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        base_request: &LlmRequest,
        reason: String,
        usage: &Usage,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "stream");
        state.finish = Some(finish_reason(&reason));
        state.raw_finish = Some(reason);
        let tokens = tokens_from_usage(usage);
        state.tokens = Some(tokens.clone());
        let cost = escape_types::serde_helpers::finite_f64(escape_llm::model_cost(
            &base_request.model.model,
            usage,
        ));
        state.cost = Some(cost);
        if let Some(details) = usage.cost_details.as_ref().filter(|map| !map.is_empty()) {
            state.cost_details = Some(details.clone());
        }
        self.inner
            .config
            .store
            .add_session_usage(
                session,
                cost,
                tokens.input,
                tokens.output,
                tokens.reasoning,
                tokens.cache.read,
                tokens.cache.write,
            )
            .await?;
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionUsageUpdated {
                session_id: Runtime::session_id(session),
                cost,
                tokens,
            },
        )
        .await?;
        Ok(())
    }
}

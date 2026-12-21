use escape_types::message::{AssistantPart, ToolState};
use escape_types::payload::{
    SessionTextDelta, SessionTextStarted, SessionToolCalled, SessionToolInputEnded,
    SessionToolInputStarted, SessionUsageUpdated,
};
use escape_types::{CacheTokens, Tokens};

use crate::runtime::{HarnessStreamEvent, Runtime, RuntimeError};

use super::super::super::assistant::{AssistantState, ordinal_u32};
use super::super::super::types::ResolvedTurn;
use super::tool::value_to_map;

impl Runtime {
    #[allow(clippy::too_many_lines)]
    pub(in crate::turn::acp) async fn apply_harness_event(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        event: HarnessStreamEvent,
        usage_recorded: &mut bool,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, None, "acp");
        let id = state.id.clone();
        match event {
            HarnessStreamEvent::TextDelta(delta) => {
                if delta.is_empty() {
                    return Ok(());
                }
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
                state.append_text(&delta);
                self.emit(
                    session,
                    &turn.directory,
                    SessionTextDelta {
                        session_id: Runtime::session_id(session),
                        assistant_message_id: id,
                        ordinal: ordinal_u32(ordinal),
                        delta,
                    },
                )
                .await?;
            }
            HarnessStreamEvent::TextEnd(text) => {
                if state.open_text.is_some() || !text.is_empty() {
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
                    if let Some(AssistantPart::Text(part)) = state.content.get_mut(ordinal)
                        && !text.is_empty()
                    {
                        part.text = text;
                    }
                    self.close_text(session, turn, state).await?;
                }
            }
            HarnessStreamEvent::ReasoningDelta(delta) => {
                if delta.is_empty() {
                    return Ok(());
                }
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
                        assistant_message_id: id,
                        ordinal: ordinal_u32(ordinal),
                        delta,
                    },
                )
                .await?;
            }
            HarnessStreamEvent::ReasoningEnd => {
                self.close_reasoning(session, turn, state).await?;
            }
            HarnessStreamEvent::ToolCallStart {
                id: call_id,
                name,
                input,
            } => {
                self.close_reasoning(session, turn, state).await?;
                self.close_text(session, turn, state).await?;
                self.mark_streamed(session, turn, state).await?;
                let created_tool = state.tool_index(&call_id).is_none();
                let index = state.ensure_tool(&call_id, &name);
                let input_map = value_to_map(input);
                if created_tool {
                    let input_text =
                        serde_json::to_string(&input_map).unwrap_or_else(|_| "{}".to_owned());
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
                    tool.name = name;
                    tool.state = ToolState::Running {
                        input: input_map.clone(),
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
                        assistant_message_id: id,
                        id: call_id,
                        input: input_map,
                        executed: false,
                        native: None,
                    },
                )
                .await?;
            }
            HarnessStreamEvent::ToolCallUpdate {
                id: call_id,
                status,
                name,
                input,
                output,
                error,
                metadata,
            } => {
                self.apply_harness_tool_update(
                    session, turn, state, &call_id, status, name, input, output, error, metadata,
                )
                .await?;
            }
            HarnessStreamEvent::Usage {
                input,
                output,
                reasoning,
                cache_read,
                cost,
            } => {
                *usage_recorded = true;
                let cost = escape_types::serde_helpers::finite_f64(cost);
                let tokens = Tokens {
                    input,
                    output,
                    reasoning,
                    cache: CacheTokens {
                        read: cache_read,
                        write: 0,
                    },
                };
                let prev_cost = state.cost.unwrap_or(0.0);
                let delta_cost =
                    escape_types::serde_helpers::finite_f64((cost - prev_cost).max(0.0));
                let prev_tokens = state.tokens.as_ref();
                let delta_input = tokens
                    .input
                    .saturating_sub(prev_tokens.map_or(0, |t| t.input))
                    .max(0);
                let delta_output = tokens
                    .output
                    .saturating_sub(prev_tokens.map_or(0, |t| t.output))
                    .max(0);
                let delta_reasoning = tokens
                    .reasoning
                    .saturating_sub(prev_tokens.map_or(0, |t| t.reasoning))
                    .max(0);
                let delta_cache_read = tokens
                    .cache
                    .read
                    .saturating_sub(prev_tokens.map_or(0, |t| t.cache.read))
                    .max(0);
                let delta_cache_write = tokens
                    .cache
                    .write
                    .saturating_sub(prev_tokens.map_or(0, |t| t.cache.write))
                    .max(0);
                state.tokens = Some(tokens.clone());
                state.cost = Some(cost);
                if delta_cost > 0.0
                    || delta_input > 0
                    || delta_output > 0
                    || delta_reasoning > 0
                    || delta_cache_read > 0
                    || delta_cache_write > 0
                {
                    self.inner
                        .config
                        .store
                        .add_session_usage(
                            session,
                            delta_cost,
                            delta_input,
                            delta_output,
                            delta_reasoning,
                            delta_cache_read,
                            delta_cache_write,
                        )
                        .await?;
                }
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
            }
        }
        Ok(())
    }
}

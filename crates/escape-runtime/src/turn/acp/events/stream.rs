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
                native,
            } => {
                self.close_reasoning(session, turn, state).await?;
                self.close_text(session, turn, state).await?;
                self.mark_streamed(session, turn, state).await?;
                let normalized =
                    escape_types::normalize_vendor_tool_call(Some(&name), None, Some(&input), None);
                let canonical_name = normalized.name;
                let input_map = value_to_map(normalized.input.unwrap_or(input));
                let native_map = super::tool::preserve_raw_tool(
                    super::tool::native_to_map(native),
                    normalized.raw_name.as_deref(),
                    &canonical_name,
                );
                let created_tool = state.tool_index(&call_id).is_none();
                let index = state.ensure_tool(&call_id, &canonical_name);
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
                            name: canonical_name.clone(),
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
                    tool.name = canonical_name;
                    if native_map.is_some() {
                        tool.native.clone_from(&native_map);
                    }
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
                        native: native_map,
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
                native,
            } => {
                self.apply_harness_tool_update(
                    session, turn, state, &call_id, status, name, input, output, error, metadata,
                    native,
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
                let incoming_cost = escape_types::serde_helpers::finite_f64(cost).max(0.0);
                let incoming_input = input.max(0);
                let incoming_output = output.max(0);
                let incoming_reasoning = reasoning.max(0);
                let incoming_cache_read = cache_read.max(0);

                let prev_had_usage = state.tokens.is_some() || state.cost.is_some();
                let prev_cost = state
                    .cost
                    .map_or(0.0, |c| escape_types::serde_helpers::finite_f64(c).max(0.0));
                let prev_tokens = state.tokens.as_ref();
                let prev_input = prev_tokens.map_or(0, |t| t.input.max(0));
                let prev_output = prev_tokens.map_or(0, |t| t.output.max(0));
                let prev_reasoning = prev_tokens.map_or(0, |t| t.reasoning.max(0));
                let prev_cache_read = prev_tokens.map_or(0, |t| t.cache.read.max(0));
                let prev_cache_write = prev_tokens.map_or(0, |t| t.cache.write.max(0));

                // Track monotonic high-water marks so downward occupancy rebounds
                // cannot lower the baseline and trigger duplicate billing deltas.
                let next_cost = incoming_cost.max(prev_cost);
                let next_tokens = Tokens {
                    input: incoming_input.max(prev_input),
                    output: incoming_output.max(prev_output),
                    reasoning: incoming_reasoning.max(prev_reasoning),
                    cache: CacheTokens {
                        read: incoming_cache_read.max(prev_cache_read),
                        write: prev_cache_write,
                    },
                };
                let delta_cost = escape_types::serde_helpers::finite_f64(next_cost - prev_cost);
                let delta_input = next_tokens.input.saturating_sub(prev_input);
                let delta_output = next_tokens.output.saturating_sub(prev_output);
                let delta_reasoning = next_tokens.reasoning.saturating_sub(prev_reasoning);
                let delta_cache_read = next_tokens.cache.read.saturating_sub(prev_cache_read);
                let delta_cache_write = next_tokens.cache.write.saturating_sub(prev_cache_write);
                let has_delta = delta_cost > 0.0
                    || delta_input > 0
                    || delta_output > 0
                    || delta_reasoning > 0
                    || delta_cache_read > 0
                    || delta_cache_write > 0;

                state.tokens = Some(next_tokens);
                state.cost = Some(next_cost);
                if has_delta {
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
                if has_delta || !prev_had_usage {
                    self.persist_assistant(session, state).await?;
                }
                if has_delta {
                    let delta_tokens = Tokens {
                        input: delta_input,
                        output: delta_output,
                        reasoning: delta_reasoning,
                        cache: CacheTokens {
                            read: delta_cache_read,
                            write: delta_cache_write,
                        },
                    };
                    self.emit(
                        session,
                        &turn.directory,
                        SessionUsageUpdated {
                            session_id: Runtime::session_id(session),
                            cost: delta_cost,
                            tokens: delta_tokens,
                        },
                    )
                    .await?;
                }
            }
            HarnessStreamEvent::QuestionRequested { request_id } => {
                self.enter_question_wait(session, &request_id);
            }
            HarnessStreamEvent::QuestionResolved { request_id } => {
                self.leave_question_wait(session, &request_id);
            }
        }
        Ok(())
    }
}

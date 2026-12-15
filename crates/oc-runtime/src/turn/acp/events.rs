//! Stream event projection from external harness turns onto durable assistant rows & SSE.

use oc_types::message::{AssistantPart, StructuredError, ToolContent, ToolState};
use oc_types::payload::{
    SessionTextDelta, SessionTextStarted, SessionToolCalled, SessionToolFailed,
    SessionToolInputEnded, SessionToolInputStarted, SessionToolProgress, SessionToolSuccess,
    SessionUsageUpdated,
};
use oc_types::{CacheTokens, Native, Tokens};
use serde_json::{Map, Value};

use crate::runtime::{HarnessStreamEvent, HarnessToolStatus, Runtime, RuntimeError};

use super::super::assistant::{AssistantState, ordinal_u32};
use super::super::types::ResolvedTurn;

impl Runtime {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn apply_harness_event(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        event: HarnessStreamEvent,
        usage_recorded: &mut bool,
    ) -> Result<(), RuntimeError> {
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
                        oc_types::payload::SessionReasoningStarted {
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
                    oc_types::payload::SessionReasoningDelta {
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
                let cost = oc_types::serde_helpers::finite_f64(cost);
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
                let delta_cost = oc_types::serde_helpers::finite_f64((cost - prev_cost).max(0.0));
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

    #[allow(clippy::too_many_arguments)]
    async fn apply_harness_tool_update(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        call_id: &str,
        status: HarnessToolStatus,
        name: Option<String>,
        input: Option<Value>,
        output: Option<String>,
        error: Option<String>,
        metadata: Option<Value>,
    ) -> Result<(), RuntimeError> {
        let created_tool = state.tool_index(call_id).is_none();
        let tool_name = name.clone().unwrap_or_else(|| "tool".to_owned());
        let index = state.ensure_tool(call_id, &tool_name);
        let meta_native = metadata.map(value_to_map);
        let mut new_input = input.map(value_to_map);
        if created_tool {
            let init_input = new_input.take().unwrap_or_default();
            self.initialize_harness_tool_call(
                session, turn, state, index, call_id, tool_name, init_input,
            )
            .await?;
        }
        match status {
            HarnessToolStatus::Pending | HarnessToolStatus::InProgress => {
                self.update_harness_tool_progress(
                    session,
                    turn,
                    state,
                    index,
                    call_id,
                    name,
                    new_input,
                    meta_native,
                )
                .await
            }
            HarnessToolStatus::Completed => {
                self.complete_harness_tool(
                    session,
                    turn,
                    state,
                    index,
                    call_id,
                    new_input,
                    output,
                    meta_native,
                )
                .await
            }
            HarnessToolStatus::Failed => {
                self.fail_harness_tool(
                    session,
                    turn,
                    state,
                    index,
                    call_id,
                    new_input,
                    output,
                    error,
                    meta_native,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn initialize_harness_tool_call(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        index: usize,
        call_id: &str,
        tool_name: String,
        init_input: Map<String, Value>,
    ) -> Result<(), RuntimeError> {
        self.close_reasoning(session, turn, state).await?;
        self.close_text(session, turn, state).await?;
        self.mark_streamed(session, turn, state).await?;
        let id = state.id.clone();
        let input_text = serde_json::to_string(&init_input).unwrap_or_else(|_| "{}".to_owned());
        self.emit(
            session,
            &turn.directory,
            SessionToolInputStarted {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                id: call_id.to_owned(),
                name: tool_name.clone(),
            },
        )
        .await?;
        self.emit(
            session,
            &turn.directory,
            SessionToolInputEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: id.clone(),
                id: call_id.to_owned(),
                text: input_text,
            },
        )
        .await?;
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            tool.name = tool_name;
            tool.state = ToolState::Running {
                input: init_input.clone(),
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
                id: call_id.to_owned(),
                input: init_input,
                executed: false,
                native: None,
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_harness_tool_progress(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        index: usize,
        call_id: &str,
        name: Option<String>,
        new_input: Option<Map<String, Value>>,
        mut meta_native: Option<Native>,
    ) -> Result<(), RuntimeError> {
        crate::turn::tools::redact_metadata(meta_native.as_mut());
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            if let Some(n) = name {
                tool.name = n;
            }
            if let ToolState::Running {
                input: cur_in,
                metadata: cur_meta,
            } = &mut tool.state
            {
                if let Some(upd) = new_input {
                    *cur_in = upd;
                }
                if let Some(ref m) = meta_native {
                    *cur_meta = Some(m.clone());
                }
            }
        }
        if let Some(m) = meta_native {
            let id = state.id.clone();
            self.persist_assistant(session, state).await?;
            self.emit(
                session,
                &turn.directory,
                SessionToolProgress {
                    session_id: Runtime::session_id(session),
                    assistant_message_id: id,
                    id: call_id.to_owned(),
                    metadata: m,
                },
            )
            .await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_harness_tool(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        index: usize,
        call_id: &str,
        new_input: Option<Map<String, Value>>,
        output: Option<String>,
        mut meta_native: Option<Native>,
    ) -> Result<(), RuntimeError> {
        let now = oc_types::now_millis();
        let id = state.id.clone();
        crate::turn::tools::redact_metadata(meta_native.as_mut());
        let text = output.filter(|s| !s.is_empty()).map_or_else(
            || "ok".to_owned(),
            |t| oc_tools::sandbox::redact_sensitive_output(&t).unwrap_or(t),
        );
        let content = vec![ToolContent::Text { text }];
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            let existing_input = current_tool_input(&tool.state);
            tool.state = ToolState::Completed {
                input: new_input.unwrap_or(existing_input),
                content: content.clone(),
                metadata: meta_native.clone(),
            };
            tool.executed = Some(true);
            tool.time.ran.get_or_insert(now);
            tool.time.completed = Some(now);
        }
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionToolSuccess {
                session_id: Runtime::session_id(session),
                assistant_message_id: id,
                id: call_id.to_owned(),
                content,
                metadata: meta_native,
                executed: true,
                native: None,
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail_harness_tool(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        index: usize,
        call_id: &str,
        new_input: Option<Map<String, Value>>,
        output: Option<String>,
        error: Option<String>,
        mut meta_native: Option<Native>,
    ) -> Result<(), RuntimeError> {
        let now = oc_types::now_millis();
        crate::turn::tools::redact_metadata(meta_native.as_mut());
        let msg = error.unwrap_or_else(|| "tool execution failed".to_owned());
        let mut structured = StructuredError::new("ToolError", msg);
        crate::turn::tools::redact_structured_error(&mut structured);
        let content = output.filter(|s| !s.is_empty()).map(|text| {
            let text = oc_tools::sandbox::redact_sensitive_output(&text).unwrap_or(text);
            vec![ToolContent::Text { text }]
        });
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            let existing_input = current_tool_input(&tool.state);
            tool.state = ToolState::Error {
                input: new_input.unwrap_or(existing_input),
                error: structured.clone(),
                content: content.clone(),
                metadata: meta_native.clone(),
            };
            tool.executed = Some(true);
            tool.time.ran.get_or_insert(now);
            tool.time.completed = Some(now);
        }
        let id = state.id.clone();
        self.persist_assistant(session, state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionToolFailed {
                session_id: Runtime::session_id(session),
                assistant_message_id: id,
                id: call_id.to_owned(),
                error: structured,
                content,
                metadata: meta_native,
                executed: true,
                native: None,
            },
        )
        .await
    }
}

fn value_to_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        other => {
            let mut map = Map::new();
            map.insert("value".to_owned(), other);
            map
        }
    }
}

fn current_tool_input(state: &ToolState) -> Map<String, Value> {
    match state {
        ToolState::Running { input, .. }
        | ToolState::Completed { input, .. }
        | ToolState::Error { input, .. } => input.clone(),
        ToolState::Streaming { .. } => Map::new(),
    }
}

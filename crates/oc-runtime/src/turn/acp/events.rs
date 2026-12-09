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
                self.mark_streamed(session, turn, state).await?;
                let (ordinal, _) = state.ensure_text();
                if let Some(AssistantPart::Text(part)) = state.content.get_mut(ordinal)
                    && !text.is_empty()
                {
                    part.text = text;
                }
                self.close_text(session, turn, state).await?;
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
                let tokens = Tokens {
                    input,
                    output,
                    reasoning,
                    cache: CacheTokens {
                        read: cache_read,
                        write: 0,
                    },
                };
                state.tokens = Some(tokens.clone());
                state.cost = Some(cost);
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
        let index = state.ensure_tool(call_id, name.as_deref().unwrap_or("tool"));
        let meta_native = metadata.map(value_to_map);
        let new_input = input.map(value_to_map);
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
    async fn update_harness_tool_progress(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut AssistantState,
        index: usize,
        call_id: &str,
        name: Option<String>,
        new_input: Option<Map<String, Value>>,
        meta_native: Option<Native>,
    ) -> Result<(), RuntimeError> {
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
        meta_native: Option<Native>,
    ) -> Result<(), RuntimeError> {
        let now = oc_types::now_millis();
        let text = output
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ok".to_owned());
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
        let id = state.id.clone();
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
        meta_native: Option<Native>,
    ) -> Result<(), RuntimeError> {
        let now = oc_types::now_millis();
        let msg = error.unwrap_or_else(|| "tool execution failed".to_owned());
        let structured = StructuredError::new("ToolError", msg);
        let content = output
            .filter(|s| !s.is_empty())
            .map(|text| vec![ToolContent::Text { text }]);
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

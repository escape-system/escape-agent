use escape_types::message::{AssistantPart, StructuredError, ToolContent, ToolState};
use escape_types::payload::{
    SessionToolCalled, SessionToolFailed, SessionToolInputEnded, SessionToolInputStarted,
    SessionToolProgress, SessionToolSuccess,
};
use escape_types::{
    CanonicalToolKind, Native, normalize_tool_input, normalize_tool_metadata,
    normalize_vendor_tool_call,
};
use serde_json::{Map, Value};

use crate::runtime::{HarnessToolStatus, Runtime, RuntimeError};

use super::super::super::assistant::AssistantState;
use super::super::super::types::ResolvedTurn;

struct NormalizedUpdate {
    kind: CanonicalToolKind,
    resolved_name: Option<String>,
    raw_name: Option<String>,
    input: Option<Value>,
}

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn apply_harness_tool_update(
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
        native: Option<Value>,
    ) -> Result<(), RuntimeError> {
        self.note_progress_from(session, Some(call_id), "acp");
        let existing_idx = state.tool_index(call_id);
        let created_tool = existing_idx.is_none();
        let (existing_name, existing_native) = existing_idx
            .and_then(|idx| match state.content.get(idx) {
                Some(AssistantPart::Tool(tool)) => Some((tool.name.clone(), tool.native.clone())),
                _ => None,
            })
            .map_or((None, None), |(n, nat)| (Some(n), nat));
        let title = extract_title(metadata.as_ref());
        let norm = normalize_update(name.as_deref(), existing_name.as_deref(), input, title);
        let tool_name = norm
            .resolved_name
            .clone()
            .or(existing_name)
            .unwrap_or_else(|| "tool".to_owned());
        let index = state.ensure_tool(call_id, &tool_name);
        let parsed_output = parse_output_json(output.as_deref());
        let meta_native = normalize_tool_metadata(
            norm.kind,
            metadata.map(value_to_map),
            parsed_output.as_ref(),
        );
        let existing_raw_tool = existing_native
            .as_ref()
            .and_then(|m| m.get("rawTool"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let effective_raw = norm.raw_name.as_deref().or(existing_raw_tool.as_deref());
        let native_map = preserve_raw_tool(
            native_to_map(native).or(existing_native),
            effective_raw,
            &tool_name,
        );
        let mut new_input = norm.input.map(value_to_map);
        if created_tool {
            let init_input = new_input.take().unwrap_or_default();
            self.initialize_harness_tool_call(
                session,
                turn,
                state,
                index,
                call_id,
                tool_name,
                init_input,
                native_map.clone(),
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
                    norm.kind,
                    norm.resolved_name,
                    new_input,
                    meta_native,
                    native_map,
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
                    norm.kind,
                    norm.resolved_name,
                    new_input,
                    output,
                    meta_native,
                    native_map,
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
                    norm.kind,
                    norm.resolved_name,
                    new_input,
                    output,
                    error,
                    meta_native,
                    native_map,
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
        native_map: Option<Native>,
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
            if native_map.is_some() {
                tool.native.clone_from(&native_map);
            }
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
                native: native_map,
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
        kind: CanonicalToolKind,
        resolved_name: Option<String>,
        new_input: Option<Map<String, Value>>,
        mut meta_native: Option<Native>,
        native_map: Option<Native>,
    ) -> Result<(), RuntimeError> {
        crate::turn::tools::redact_metadata(meta_native.as_mut());
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            let renamed = apply_resolved_name(&mut tool.name, resolved_name);
            if native_map.is_some() {
                tool.native.clone_from(&native_map);
            }
            if let ToolState::Running {
                input: cur_in,
                metadata: cur_meta,
            } = &mut tool.state
            {
                if let Some(upd) = new_input {
                    *cur_in = upd;
                } else if renamed {
                    *cur_in = normalize_existing_input(kind, std::mem::take(cur_in));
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
        kind: CanonicalToolKind,
        resolved_name: Option<String>,
        new_input: Option<Map<String, Value>>,
        output: Option<String>,
        mut meta_native: Option<Native>,
        native_map: Option<Native>,
    ) -> Result<(), RuntimeError> {
        let now = escape_types::now_millis();
        let id = state.id.clone();
        crate::turn::tools::redact_metadata(meta_native.as_mut());
        let text = output.filter(|s| !s.is_empty()).map_or_else(
            || "ok".to_owned(),
            |t| escape_tools::sandbox::redact_sensitive_output(&t).unwrap_or(t),
        );
        let content = vec![ToolContent::Text { text }];
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            let renamed = apply_resolved_name(&mut tool.name, resolved_name);
            let existing_input = current_tool_input(&tool.state);
            let input = new_input.unwrap_or_else(|| {
                if renamed {
                    normalize_existing_input(kind, existing_input)
                } else {
                    existing_input
                }
            });
            if native_map.is_some() {
                tool.native.clone_from(&native_map);
            }
            tool.state = ToolState::Completed {
                input,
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
                native: native_map,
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
        kind: CanonicalToolKind,
        resolved_name: Option<String>,
        new_input: Option<Map<String, Value>>,
        output: Option<String>,
        error: Option<String>,
        mut meta_native: Option<Native>,
        native_map: Option<Native>,
    ) -> Result<(), RuntimeError> {
        let now = escape_types::now_millis();
        crate::turn::tools::redact_metadata(meta_native.as_mut());
        let msg = error.unwrap_or_else(|| "tool execution failed".to_owned());
        let mut structured = StructuredError::new("ToolError", msg);
        crate::turn::tools::redact_structured_error(&mut structured);
        let content = output.filter(|s| !s.is_empty()).map(|text| {
            let text = escape_tools::sandbox::redact_sensitive_output(&text).unwrap_or(text);
            vec![ToolContent::Text { text }]
        });
        if let Some(AssistantPart::Tool(tool)) = state.content.get_mut(index) {
            let renamed = apply_resolved_name(&mut tool.name, resolved_name);
            let existing_input = current_tool_input(&tool.state);
            let input = new_input.unwrap_or_else(|| {
                if renamed {
                    normalize_existing_input(kind, existing_input)
                } else {
                    existing_input
                }
            });
            if native_map.is_some() {
                tool.native.clone_from(&native_map);
            }
            tool.state = ToolState::Error {
                input,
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
                native: native_map,
            },
        )
        .await
    }
}

fn normalize_update(
    incoming_name: Option<&str>,
    existing_name: Option<&str>,
    input: Option<Value>,
    title: Option<&str>,
) -> NormalizedUpdate {
    if let Some(raw) = incoming_name.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = normalize_vendor_tool_call(Some(raw), None, input.as_ref(), title);
        return NormalizedUpdate {
            kind: normalized.kind,
            resolved_name: Some(normalized.name),
            raw_name: normalized.raw_name,
            input: normalized.input.or(input),
        };
    }
    if let Some(prev) = existing_name.filter(|s| !s.is_empty() && *s != "tool") {
        let kind = CanonicalToolKind::classify(Some(prev), None);
        let normalized_input = normalize_tool_input(kind, input.as_ref());
        return NormalizedUpdate {
            kind,
            resolved_name: None,
            raw_name: None,
            input: normalized_input.or(input),
        };
    }
    let normalized = normalize_vendor_tool_call(None, None, input.as_ref(), title);
    NormalizedUpdate {
        kind: normalized.kind,
        resolved_name: Some(normalized.name),
        raw_name: normalized.raw_name,
        input: normalized.input.or(input),
    }
}

fn apply_resolved_name(target: &mut String, resolved_name: Option<String>) -> bool {
    if let Some(name) = resolved_name
        && *target != name
    {
        *target = name;
        return true;
    }
    false
}

fn normalize_existing_input(
    kind: CanonicalToolKind,
    existing: Map<String, Value>,
) -> Map<String, Value> {
    if existing.is_empty() {
        return existing;
    }
    let val = Value::Object(existing);
    match normalize_tool_input(kind, Some(&val)) {
        Some(Value::Object(map)) => map,
        _ => match val {
            Value::Object(map) => map,
            _ => Map::new(),
        },
    }
}

fn extract_title(metadata: Option<&Value>) -> Option<&str> {
    metadata
        .and_then(|m| m.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_output_json(output: Option<&str>) -> Option<Value> {
    let trimmed = output?.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    serde_json::from_str::<Value>(trimmed).ok()
}

pub(super) fn preserve_raw_tool(
    mut native_map: Option<Native>,
    raw_name: Option<&str>,
    canonical_name: &str,
) -> Option<Native> {
    let Some(raw) = raw_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return native_map;
    };
    let renamed = raw != canonical_name;
    let needs_tool = native_map
        .as_ref()
        .is_some_and(|map| !map.contains_key("tool"));
    if renamed || needs_tool {
        let map = native_map.get_or_insert_with(Map::new);
        if !map.contains_key("tool") {
            map.insert("tool".to_owned(), Value::String(raw.to_owned()));
        }
        if renamed && !map.contains_key("rawTool") {
            map.insert("rawTool".to_owned(), Value::String(raw.to_owned()));
        }
    }
    native_map
}

pub(super) fn native_to_map(value: Option<Value>) -> Option<Native> {
    match value {
        Some(Value::Object(map)) if !map.is_empty() => Some(map),
        Some(Value::Null) | None => None,
        Some(other) => {
            let mut map = Map::new();
            map.insert("value".to_owned(), other);
            Some(map)
        }
    }
}

pub(super) fn value_to_map(value: Value) -> Map<String, Value> {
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

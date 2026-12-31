//! Protocol normalization for Antigravity ACP quirks.
//!
//! Mirrors T3 Code's hardened runtime layer:
//! - `ReadRepair`: marks `client_view_file` reads served via `fs/read_text_file`
//!   as completed instead of letting `agy` fail them on subsequent step errors.
//! - `UpdateStepsPlanNormalizer`: lifts `Run update_steps` tool calls into native
//!   ACP `plan` updates.
//! - Bounding & cleanup: bounds large tool outputs while keeping pending
//!   commands untruncated for approval cards, strips injected `toolSummary` on
//!   proxied `escape-agent` / `opencode` MCP calls, coerces non-zero `run_command`
//!   exits to `failed`, extracts security warnings, sorts `ask_question` `q1..q10`
//!   numerically with `qN_other` folding, and resolves native `interaction_*` questions.

mod interaction;
mod payload;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::protocol::{SessionUpdate, ToolCall, ToolCallLocation, ToolCallStatus, ToolCallUpdate};
use super::tool_names::READ_PATH_KEYS;

pub use interaction::{
    ElicitationAction, ElicitationResponse, NormalizedElicitationForm, NormalizedQuestion,
    QuestionChoice, extract_elicitation_form, extract_security_warning,
    extract_user_input_question, is_user_input_request, resolve_elicitation_answers,
    resolve_user_input_answer,
};
pub use payload::{
    TOOL_TEXT_LIMIT, bound_head_command, bound_tail_text, extract_command,
    normalize_session_update, normalize_session_update_in_roots, strip_inline_data_uris,
};

// ---------------------------------------------------------------------------
// Session mode translation
// ---------------------------------------------------------------------------

/// Always keep `agy` ACP session mode in `"default"` when escape-agent enforces
/// permission policies on the client side, preventing `agy`'s internal auto-approve
/// from bypassing escape-agent's deny/approval rules.
#[must_use]
pub const fn wire_session_mode(_requested_mode: &str) -> &'static str {
    "default"
}

/// Maps Antigravity mode IDs (`yolo`, `auto_edit`, `auto`, `default`) to escape-agent policy names.
#[must_use]
pub fn permission_policy_for_mode(mode_id: &str) -> Option<&'static str> {
    match mode_id {
        "yolo" => Some("full-access"),
        "auto_edit" => Some("auto-accept-edits"),
        "auto" => Some("auto"),
        "default" => Some("approval-required"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// ReadRepair
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadOutcome {
    Served,
    Refused,
}

#[derive(Debug)]
struct OpenRead {
    path: String,
    outcome: Option<ReadOutcome>,
}

/// Correlates native `client_view_file` tool calls with `fs/read_text_file`
/// results so reads already served to the agent complete cleanly even if `agy`
/// closes them with an unrelated error later in the turn.
#[derive(Debug, Default)]
pub struct ReadRepair {
    open_reads: HashMap<(String, String), OpenRead>,
    open_order: Vec<(String, String)>,
    early_outcomes: Vec<(Option<String>, String, ReadOutcome)>,
}

impl ReadRepair {
    /// Creates an empty tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears pending state across all sessions so stale rows never match.
    pub fn reset(&mut self) {
        self.open_reads.clear();
        self.open_order.clear();
        self.early_outcomes.clear();
    }

    /// Clears pending state only for `session_id`, isolating concurrent prompts.
    pub fn reset_session(&mut self, session_id: &str) {
        self.open_reads.retain(|(sid, _), _| sid != session_id);
        let remaining = &self.open_reads;
        self.open_order.retain(|key| remaining.contains_key(key));
        self.early_outcomes
            .retain(|(sid, _, _)| sid.as_deref() != Some(session_id));
    }

    /// Records a `fs/read_text_file` attempt without session scoping (legacy helper).
    pub fn attempted(&mut self, path: &str, served: bool) -> Option<(String, String)> {
        self.attempted_inner(None, path, served)
    }

    /// Records a `fs/read_text_file` attempt scoped strictly to `session_id`.
    pub fn attempted_for_session(
        &mut self,
        session_id: &str,
        path: &str,
        served: bool,
    ) -> Option<(String, String)> {
        self.attempted_inner(Some(session_id), path, served)
    }

    fn attempted_inner(
        &mut self,
        session_id: Option<&str>,
        path: &str,
        served: bool,
    ) -> Option<(String, String)> {
        let outcome = if served {
            ReadOutcome::Served
        } else {
            ReadOutcome::Refused
        };
        for key in &self.open_order {
            if session_id.is_some_and(|sid| key.0 != sid) {
                continue;
            }
            if let Some(entry) = self.open_reads.get_mut(key)
                && entry.path == path
                && entry.outcome.is_none()
            {
                entry.outcome = Some(outcome);
                return served.then(|| (key.0.clone(), key.1.clone()));
            }
        }
        self.early_outcomes
            .push((session_id.map(str::to_owned), path.to_owned(), outcome));
        None
    }

    /// Repairs `client_view_file` tool call notifications in place.
    #[must_use]
    pub fn repair(&mut self, session_id: &str, update: SessionUpdate) -> SessionUpdate {
        match update {
            SessionUpdate::ToolCall(mut call) => {
                if let Some(path) = extract_client_read_path(
                    call.kind.as_deref(),
                    call.raw_input.as_ref(),
                    call.locations.as_deref().unwrap_or(&[]),
                ) {
                    self.register_open(session_id, &call.tool_call_id, path);
                }
                let agent_finished = matches!(
                    call.status,
                    ToolCallStatus::Completed | ToolCallStatus::Failed
                );
                if let Some(outcome) = self.outcome_for(session_id, &call.tool_call_id) {
                    apply_read_repair_to_call(&mut call, outcome);
                }
                if agent_finished {
                    self.remove_open(session_id, &call.tool_call_id);
                }
                SessionUpdate::ToolCall(call)
            }
            SessionUpdate::ToolCallUpdate(mut upd) => {
                if let Some(path) = extract_client_read_path(
                    upd.kind.as_deref(),
                    upd.raw_input.as_ref(),
                    upd.locations.as_deref().unwrap_or(&[]),
                ) {
                    self.register_open(session_id, &upd.tool_call_id, path);
                }
                let agent_finished = matches!(
                    upd.status,
                    Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
                );
                if let Some(outcome) = self.outcome_for(session_id, &upd.tool_call_id) {
                    apply_read_repair_to_update(&mut upd, outcome);
                }
                if agent_finished {
                    self.remove_open(session_id, &upd.tool_call_id);
                }
                SessionUpdate::ToolCallUpdate(upd)
            }
            other => other,
        }
    }

    fn register_open(&mut self, session_id: &str, tool_call_id: &str, path: String) {
        let key = (session_id.to_owned(), tool_call_id.to_owned());
        if self.open_reads.contains_key(&key) {
            return;
        }
        let early_pos = self
            .early_outcomes
            .iter()
            .position(|(sid, p, _)| p == &path && sid.as_deref().is_none_or(|s| s == session_id));
        let outcome = early_pos.map(|idx| self.early_outcomes.remove(idx).2);
        self.open_reads
            .insert(key.clone(), OpenRead { path, outcome });
        self.open_order.push(key);
    }

    fn outcome_for(&self, session_id: &str, tool_call_id: &str) -> Option<ReadOutcome> {
        self.open_reads
            .get(&(session_id.to_owned(), tool_call_id.to_owned()))
            .and_then(|entry| entry.outcome)
    }

    fn remove_open(&mut self, session_id: &str, tool_call_id: &str) {
        let key = (session_id.to_owned(), tool_call_id.to_owned());
        self.open_reads.remove(&key);
        self.open_order.retain(|existing| existing != &key);
    }
}

fn extract_client_read_path(
    kind: Option<&str>,
    raw_input: Option<&Value>,
    locations: &[ToolCallLocation],
) -> Option<String> {
    if kind != Some("read") {
        return None;
    }
    first_non_blank_str(raw_input, READ_PATH_KEYS)
        .map(str::to_owned)
        .or_else(|| locations.first().map(|l| l.path.clone()))
}

fn apply_read_repair_to_call(call: &mut ToolCall, outcome: ReadOutcome) {
    if outcome != ReadOutcome::Served {
        return;
    }
    match call.status {
        ToolCallStatus::Pending | ToolCallStatus::InProgress => {
            call.status = ToolCallStatus::Completed;
        }
        ToolCallStatus::Failed => {
            call.status = ToolCallStatus::Completed;
            call.raw_output = None;
        }
        ToolCallStatus::Completed | ToolCallStatus::Unknown(_) => {}
    }
}

fn apply_read_repair_to_update(upd: &mut ToolCallUpdate, outcome: ReadOutcome) {
    if outcome != ReadOutcome::Served {
        return;
    }
    match upd.status {
        Some(ToolCallStatus::Pending | ToolCallStatus::InProgress) => {
            upd.status = Some(ToolCallStatus::Completed);
        }
        Some(ToolCallStatus::Failed) => {
            upd.status = Some(ToolCallStatus::Completed);
            upd.raw_output = None;
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// UpdateSteps -> Plan normalization
// ---------------------------------------------------------------------------

/// Translates `Run update_steps` tool calls into native ACP `plan` updates
/// while dropping id-only follow-up tool updates for those calls.
#[derive(Debug, Default)]
pub struct UpdateStepsPlanNormalizer {
    tracked_calls: HashSet<String>,
}

impl UpdateStepsPlanNormalizer {
    /// Creates an empty normalizer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops any incomplete `update_steps` call tracking for `session_id` at turn boundaries.
    pub fn reset_session(&mut self, session_id: &str) {
        let prefix = format!("{session_id}\0");
        self.tracked_calls.retain(|k| !k.starts_with(&prefix));
    }

    /// Transforms `update` or returns `None` if an `update_steps` follow-up carries no steps.
    #[must_use]
    pub fn process(&mut self, session_id: &str, update: SessionUpdate) -> Option<SessionUpdate> {
        let (tool_call_id, title, kind, status, raw_input) = match &update {
            SessionUpdate::ToolCall(call) => (
                call.tool_call_id.as_str(),
                Some(call.title.as_str()),
                call.kind.as_deref(),
                Some(&call.status),
                call.raw_input.as_ref(),
            ),
            SessionUpdate::ToolCallUpdate(upd) => (
                upd.tool_call_id.as_str(),
                upd.title.as_deref(),
                upd.kind.as_deref(),
                upd.status.as_ref(),
                upd.raw_input.as_ref(),
            ),
            _ => return Some(update),
        };
        let key = format!("{session_id}\0{tool_call_id}");
        if title == Some("Run update_steps") && matches!(kind, None | Some("other")) {
            self.tracked_calls.insert(key.clone());
        }
        if !self.tracked_calls.contains(&key) {
            return Some(update);
        }
        if matches!(
            status,
            Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
        ) {
            self.tracked_calls.remove(&key);
        }
        let entries = parse_update_steps(raw_input)?;
        Some(SessionUpdate::Plan(json!({
            "sessionUpdate": "plan",
            "entries": entries,
        })))
    }
}

fn parse_update_steps(raw_input: Option<&Value>) -> Option<Vec<Value>> {
    let steps = raw_input?.as_object()?.get("steps")?.as_array()?;
    let mut entries = Vec::with_capacity(steps.len());
    for step in steps {
        let Some(obj) = step.as_object() else {
            continue;
        };
        let Some(title) = obj.get("title").and_then(Value::as_str) else {
            continue;
        };
        let status = match obj.get("status").and_then(Value::as_str) {
            Some("done" | "completed") => "completed",
            Some("in_progress") => "in_progress",
            _ => "pending",
        };
        entries.push(json!({
            "content": title,
            "priority": "medium",
            "status": status,
        }));
    }
    Some(entries)
}

pub(super) fn first_non_blank_str<'a>(val: Option<&'a Value>, keys: &[&str]) -> Option<&'a str> {
    let obj = val?.as_object()?;
    for &key in keys {
        if let Some(s) = obj.get(key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s);
        }
    }
    None
}

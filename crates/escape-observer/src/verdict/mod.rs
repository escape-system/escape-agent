//! Strict parsing and validation of the observer verdict.
//!
//! The model must answer with one JSON object (optionally inside a fenced
//! code block tagged `json`). Unknown actions are errors: silently mapping
//! them to `none` would hide a model failure and let a broken prompt look
//! healthy. Unknown *fields* are ignored, as allowed by
//! `docs/08-goals-observer.md` §3.

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ObserverConfig;

/// Maximum `reason` characters.
pub const MAX_REASON_CHARS: usize = 160;
/// Maximum `reason` words.
pub const MAX_REASON_WORDS: usize = 20;
/// Maximum repair reason characters (same as `reason`).
pub const MAX_REPAIR_REASON_CHARS: usize = MAX_REASON_CHARS;

/// What the observer wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserverAction {
    /// Nothing.
    None,
    /// Inject a synthetic nudge into the target session.
    Nudge,
    /// Run `digest` over the target.
    Inspect,
    /// Apply a repair command.
    Repair,
    /// Mark the goal done (evidence required).
    GoalDone,
    /// Mark the goal blocked.
    GoalBlocked,
    /// Mark the goal failed.
    GoalFailed,
}

impl ObserverAction {
    /// Wire name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Nudge => "nudge",
            Self::Inspect => "inspect",
            Self::Repair => "repair",
            Self::GoalDone => "goal_done",
            Self::GoalBlocked => "goal_blocked",
            Self::GoalFailed => "goal_failed",
        }
    }

    /// Every action except `none` must name a target.
    #[must_use]
    pub fn requires_target(self) -> bool {
        self != Self::None
    }

    /// Whether this action mutates goal state.
    #[must_use]
    pub fn is_goal(self) -> bool {
        matches!(self, Self::GoalDone | Self::GoalBlocked | Self::GoalFailed)
    }
}

/// Repair command kinds (`docs/08` §4, `docs/34` §4.4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepairKind {
    /// Ladder step 1: durable observer note to the target session/parent.
    /// Non-destructive.
    Notify,
    /// Ladder step 2: inject guidance at the next step boundary.
    /// Non-destructive.
    Steer,
    /// Ladder step 3: idempotently requeue a job/tool. Non-destructive;
    /// non-idempotent tools refuse and fall back to `Notify`.
    Requeue,
    /// Ladder step 4: write a durable `checkpoint.created` and await commit.
    /// Non-destructive.
    Checkpoint,
    /// Re-run a failed tool call. Idempotent tools only.
    ///
    /// Legacy wire name (`retry_tool`) for the requeue ladder step; retained
    /// for backward compatibility.
    RetryTool,
    /// Destructive ladder step: cancel a hung tool. Never used on `subagent`.
    CancelTool,
    /// Destructive ladder step: cancel and respawn a child session with the
    /// same prompt.
    RestartSubagent,
    /// Destructive ladder step: force compaction on the target.
    CompactContext,
    /// Switch the target to the escalation model.
    SwitchModel,
    /// Re-deliver the last user prompt.
    Repost,
    /// Ask the runtime to grant the target a bounded step-budget extension.
    RequestBudgetExtension,
}

impl RepairKind {
    /// Wire name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Steer => "steer",
            Self::Requeue => "requeue",
            Self::Checkpoint => "checkpoint",
            Self::RetryTool => "retry_tool",
            Self::CancelTool => "cancel_tool",
            Self::RestartSubagent => "restart_subagent",
            Self::CompactContext => "compact_context",
            Self::SwitchModel => "switch_model",
            Self::Repost => "repost",
            Self::RequestBudgetExtension => "request_budget_extension",
        }
    }

    /// Whether this kind interrupts or destroys in-flight work.
    ///
    /// Destructive kinds are accepted only after the progress-aware hard
    /// window and a prior non-destructive ladder attempt (or an expired hard
    /// deadline), and never against a parent/coordinator with active children.
    #[must_use]
    pub fn is_destructive(self) -> bool {
        matches!(
            self,
            Self::CancelTool | Self::RestartSubagent | Self::CompactContext
        )
    }

    /// Whether this kind is a non-destructive ladder attempt that counts
    /// toward the precondition for a destructive repair.
    #[must_use]
    pub fn is_ladder_non_destructive(self) -> bool {
        matches!(
            self,
            Self::Notify | Self::Steer | Self::Requeue | Self::Checkpoint | Self::RetryTool
        )
    }
}

/// A repair command with its kind-specific arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Repair {
    /// What to do.
    pub kind: Option<RepairKind>,
    /// Arguments interpreted by the host executor.
    pub args: Value,
}

impl Default for Repair {
    fn default() -> Self {
        Self {
            kind: None,
            args: Value::Object(serde_json::Map::new()),
        }
    }
}

/// A validated observer verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObserverVerdict {
    /// Chosen action.
    pub action: ObserverAction,
    /// Session id or tool-call id the action applies to.
    pub target: Option<String>,
    /// Why the observer intervened (≤ 20 words, ≤ 160 chars).
    pub reason: String,
    /// Nudge text (≤ `nudge_max_chars`).
    pub message: Option<String>,
    /// Repair command, present iff `action == Repair`.
    pub repair: Option<Repair>,
    /// Evidence ids for `goal_done`.
    pub goal_evidence: Vec<String>,
}

impl ObserverVerdict {
    /// A verdict that asks for nothing.
    #[must_use]
    pub fn none(reason: impl Into<String>) -> Self {
        Self {
            action: ObserverAction::None,
            target: None,
            reason: reason.into(),
            message: None,
            repair: None,
            goal_evidence: Vec::new(),
        }
    }
}

/// Verdict validation failures. All are model failures unless noted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerdictError {
    /// Not a JSON object at all.
    #[error("verdict is not a JSON object: {0}")]
    InvalidJson(String),
    /// The action field is missing or not a string.
    #[error("verdict action is missing or not a string")]
    MissingAction,
    /// The action is not one of the documented values.
    #[error("unknown observer action: {0}")]
    UnknownAction(String),
    /// A required field is absent or empty.
    #[error("verdict field is missing or empty: {0}")]
    MissingField(&'static str),
    /// `reason` exceeds 20 words.
    #[error("verdict reason has {0} words (max 20)")]
    ReasonTooManyWords(usize),
    /// `reason` exceeds 160 characters.
    #[error("verdict reason has {0} characters (max 160)")]
    ReasonTooLong(usize),
    /// Nudge text is missing.
    #[error("nudge verdict requires a message")]
    MissingMessage,
    /// Nudge text is too long.
    #[error("nudge message has {0} characters (max {1})")]
    MessageTooLong(usize, usize),
    /// Repair action without a repair object.
    #[error("repair verdict requires a repair object")]
    RepairRequired,
    /// Repair object with a non-repair action.
    #[error("repair object is only valid with action=repair")]
    RepairNotAllowed,
    /// Repair object without a kind.
    #[error("repair object requires a kind")]
    MissingRepairKind,
    /// Unknown repair kind.
    #[error("unknown repair kind: {0}")]
    UnknownRepairKind(String),
    /// `goal_done` requires evidence ids.
    #[error("goal_done requires at least one evidence id")]
    MissingEvidence,
}

/// Parse and validate a model verdict.
///
/// Accepts bare JSON or a single ```json / ``` fence. Unknown fields are
/// ignored; every documented rule is enforced.
pub fn parse_verdict(text: &str, cfg: &ObserverConfig) -> Result<ObserverVerdict, VerdictError> {
    let body = unwrap_fence(text);
    let value: Value =
        serde_json::from_str(body).map_err(|error| VerdictError::InvalidJson(error.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| VerdictError::InvalidJson("expected an object".to_owned()))?;

    let action_value = object.get("action").ok_or(VerdictError::MissingAction)?;
    let action_name = action_value.as_str().ok_or(VerdictError::MissingAction)?;
    let action = parse_action(action_name)?;

    let raw_reason = optional_string(object.get("reason"))?.unwrap_or_default();
    let reason = normalize_reason(&raw_reason, action)?;

    let target = optional_string(object.get("target"))?.filter(|value| !value.is_empty());
    if action.requires_target() && target.is_none() {
        return Err(VerdictError::MissingField("target"));
    }

    let mut message = optional_string(object.get("message"))?.filter(|value| !value.is_empty());
    if action == ObserverAction::Nudge {
        let text = message.as_deref().ok_or(VerdictError::MissingMessage)?;
        // A nudge a few characters over the cap is still a usable nudge.
        // Rejecting the whole verdict turned a slightly long message into an
        // `observer.unavailable` outage, so the text is cut on a character
        // boundary instead, the same way strip `why`/`outcome` are capped.
        if text.chars().count() > cfg.nudge_max_chars {
            message = Some(truncate_chars(text, cfg.nudge_max_chars));
        }
    }

    let repair = match object.get("repair") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_repair(value)?),
    };
    match (action, repair.as_ref()) {
        (ObserverAction::Repair, None) => return Err(VerdictError::RepairRequired),
        (ObserverAction::Repair, Some(_)) | (_, None) => {}
        (_, Some(_)) => return Err(VerdictError::RepairNotAllowed),
    }

    let goal_evidence = match object.get("goal_evidence") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => string_array(value, "goal_evidence")?,
    };
    if action == ObserverAction::GoalDone && goal_evidence.is_empty() {
        return Err(VerdictError::MissingEvidence);
    }

    Ok(ObserverVerdict {
        action,
        target,
        reason,
        message,
        repair,
        goal_evidence,
    })
}

/// Strip optional `<think>...</think>` reasoning blocks (case-insensitive,
/// including multiple blocks or leading prose) and surrounding Markdown code
/// fences, falling back to the last valid balanced JSON object inside prose.
pub(crate) fn unwrap_fence(text: &str) -> &str {
    let mut trimmed = text.trim();
    // Strip any leading `<think>...</think>` reasoning blocks case-insensitively.
    loop {
        let lower = trimmed.to_ascii_lowercase();
        let Some(open) = lower.find("<think>") else {
            break;
        };
        let after_open = open + "<think>".len();
        let Some(rel_close) = lower[after_open..].find("</think>") else {
            break;
        };
        let end = after_open + rel_close + "</think>".len();
        if open == 0 {
            trimmed = trimmed[end..].trim();
        } else {
            // Only advance past a leading/mid-prose think block if JSON follows it.
            let tail = trimmed[end..].trim();
            if tail.contains('{') {
                trimmed = tail;
            } else {
                break;
            }
        }
    }
    if let Some(start) = trimmed.find("```") {
        let after_start = &trimmed[start + 3..];
        let after_tag = if after_start.len() >= 4 && after_start[..4].eq_ignore_ascii_case("json") {
            &after_start[4..]
        } else {
            after_start
        };
        let after_tag = after_tag.trim_start_matches(['\r', '\n', ' ']);
        if let Some(end) = after_tag.find("```") {
            return after_tag[..end].trim();
        }
    }
    if !trimmed.starts_with('{')
        && let Some(candidate) = extract_balanced_json_object(trimmed)
    {
        return candidate;
    }
    trimmed
}

/// Scan balanced top-level `{...}` slices in `text`, preferring the last slice
/// that parses as a JSON object containing `"action"` or `"verdict"`.
fn extract_balanced_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start: Option<usize> = None;
    let mut last_valid: Option<&str> = None;
    let mut last_preferred: Option<&str> = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth += 1;
            }
            b'}' => {
                if depth == 0 {
                    continue;
                }
                depth -= 1;
                if depth == 0
                    && let Some(s) = start.take()
                {
                    let slice = text[s..=idx].trim();
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(slice) {
                        last_valid = Some(slice);
                        if map.contains_key("action") || map.contains_key("verdict") {
                            last_preferred = Some(slice);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    last_preferred.or(last_valid)
}

/// Cut `text` to at most `max` characters, ending in `…` when shortened.
fn truncate_chars(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out.push('…');
    out
}

fn parse_action(name: &str) -> Result<ObserverAction, VerdictError> {
    match name {
        "none" => Ok(ObserverAction::None),
        "nudge" => Ok(ObserverAction::Nudge),
        "inspect" => Ok(ObserverAction::Inspect),
        "repair" => Ok(ObserverAction::Repair),
        "goal_done" => Ok(ObserverAction::GoalDone),
        "goal_blocked" => Ok(ObserverAction::GoalBlocked),
        "goal_failed" => Ok(ObserverAction::GoalFailed),
        other => Err(VerdictError::UnknownAction(other.to_owned())),
    }
}

fn parse_repair(value: &Value) -> Result<Repair, VerdictError> {
    let object = value
        .as_object()
        .ok_or_else(|| VerdictError::InvalidJson("repair must be an object".to_owned()))?;
    let kind_value = object.get("kind").ok_or(VerdictError::MissingRepairKind)?;
    let kind_name = kind_value.as_str().ok_or(VerdictError::MissingRepairKind)?;
    let kind = match kind_name {
        "notify" => RepairKind::Notify,
        "steer" => RepairKind::Steer,
        "requeue" => RepairKind::Requeue,
        "checkpoint" => RepairKind::Checkpoint,
        "retry_tool" => RepairKind::RetryTool,
        "cancel_tool" => RepairKind::CancelTool,
        "restart_subagent" => RepairKind::RestartSubagent,
        "compact_context" => RepairKind::CompactContext,
        "switch_model" => RepairKind::SwitchModel,
        "repost" => RepairKind::Repost,
        "request_budget_extension" => RepairKind::RequestBudgetExtension,
        other => return Err(VerdictError::UnknownRepairKind(other.to_owned())),
    };
    let args = match object.get("args") {
        None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
        Some(value) => value.clone(),
    };
    if !args.is_object() {
        return Err(VerdictError::InvalidJson(
            "repair args must be an object".to_owned(),
        ));
    }
    Ok(Repair {
        kind: Some(kind),
        args,
    })
}

fn normalize_reason(reason: &str, action: ObserverAction) -> Result<String, VerdictError> {
    let trimmed = reason.trim();
    if action != ObserverAction::None && trimmed.is_empty() {
        return Err(VerdictError::MissingField("reason"));
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    let mut out = if words.len() > MAX_REASON_WORDS {
        format!("{}…", words[..MAX_REASON_WORDS].join(" "))
    } else {
        trimmed.to_owned()
    };
    if out.chars().count() > MAX_REASON_CHARS {
        out = truncate_chars(&out, MAX_REASON_CHARS);
    }
    Ok(out)
}

fn optional_string(value: Option<&Value>) -> Result<Option<String>, VerdictError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(VerdictError::InvalidJson(
            "expected a string field".to_owned(),
        )),
    }
}

fn string_array(value: &Value, field: &'static str) -> Result<Vec<String>, VerdictError> {
    let array = value.as_array().ok_or(VerdictError::InvalidJson(format!(
        "{field} must be an array"
    )))?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let text = item
            .as_str()
            .ok_or_else(|| VerdictError::InvalidJson(format!("{field} must contain strings")))?;
        if !text.is_empty() {
            out.push(text.to_owned());
        }
    }
    Ok(out)
}

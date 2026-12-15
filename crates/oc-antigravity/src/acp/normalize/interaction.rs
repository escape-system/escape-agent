use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::super::protocol::{RequestPermissionOutcome, RequestPermissionParams};
use super::TOOL_TEXT_LIMIT;

const SECURITY_WARNING_META_KEY: &str = "agy.security.warning";
const WARNING_TEXT_LIMIT: usize = 512;
const QUESTION_LABEL_LIMIT: usize = 512;

/// Extracts optional `agy.security.warning` text attached to `PermissionOption.meta`.
#[must_use]
pub fn extract_security_warning(meta: Option<&Value>) -> Option<String> {
    let obj = meta?.as_object()?;
    let warning = obj.get(SECURITY_WARNING_META_KEY)?.as_object()?;
    let text = warning
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            warning
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })?;
    if text.chars().count() > WARNING_TEXT_LIMIT {
        let truncated: String = text.chars().take(WARNING_TEXT_LIMIT - 3).collect();
        Some(format!("{truncated}..."))
    } else {
        Some(text.to_owned())
    }
}

/// Whether `requestPermission` is actually an `interaction_*` question prompt.
#[must_use]
pub fn is_user_input_request(req: &RequestPermissionParams) -> bool {
    req.tool_call.tool_call_id.starts_with("interaction_")
}

/// Option shown in an interactive user question UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionChoice {
    /// Choice wire identifier (`optionId` or enum string value).
    pub value: String,
    /// Human-readable label.
    pub label: String,
    /// Description shown below the label.
    pub description: String,
}

/// Normalized question extracted from either `interaction_*` permission or MCP elicitation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedQuestion {
    /// Question ID (`q1`, `interaction_...`).
    pub id: String,
    /// Short section header (`Question 1`).
    pub header: String,
    /// Full prompt text shown to the user.
    pub question: String,
    /// Whether multiple options can be selected.
    pub multi_select: bool,
    /// Whether freeform custom text (`qN_other`) is accepted.
    pub allow_custom_answer: bool,
    /// Ordered choice list.
    pub options: Vec<QuestionChoice>,
}

/// Action returned for `elicitation/create`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElicitationAction {
    /// Submitted answers matching requested JSON schema.
    Accept,
    /// User declined or cancelled the prompt.
    Cancel,
}

/// Wire JSON-RPC response payload for `elicitation/create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationResponse {
    /// Chosen action.
    pub action: ElicitationAction,
    /// Structured form payload when `action == Accept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
}

/// Parsed `ask_question` form plus internal metadata for mapping answers back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedElicitationForm {
    /// Ordered, custom-answer-folded questions ready for UI presentation.
    pub questions: Vec<NormalizedQuestion>,
    multi_select_values: BTreeMap<String, HashSet<String>>,
    folded_other_fields: BTreeMap<String, String>,
}

/// Extracts a normalized choice question from an `interaction_*` permission request.
#[must_use]
pub fn extract_user_input_question(req: &RequestPermissionParams) -> Option<NormalizedQuestion> {
    if !is_user_input_request(req) || req.options.is_empty() {
        return None;
    }
    let mut seen = HashSet::new();
    for opt in &req.options {
        let id = opt.option_id.trim();
        if id.is_empty() || !seen.insert(id.to_owned()) {
            return None;
        }
    }
    let title = req
        .tool_call
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Choose an option.");
    let options: Vec<QuestionChoice> = req
        .options
        .iter()
        .filter(|o| o.kind != "reject_always")
        .map(|o| {
            let raw_label = o.name.trim();
            let lbl = if raw_label.is_empty() {
                bound_question_text(&o.option_id, QUESTION_LABEL_LIMIT)
            } else {
                bound_question_text(raw_label, QUESTION_LABEL_LIMIT)
            };
            QuestionChoice {
                value: o.option_id.clone(),
                label: lbl.clone(),
                description: lbl,
            }
        })
        .collect();
    if options.is_empty() {
        return None;
    }
    Some(NormalizedQuestion {
        id: req.tool_call.tool_call_id.clone(),
        header: "Question".to_owned(),
        question: bound_question_text(title, TOOL_TEXT_LIMIT),
        multi_select: false,
        allow_custom_answer: false,
        options,
    })
}

/// Maps a user choice (`optionId` or exact unique label) back into [`RequestPermissionOutcome`].
#[must_use]
pub fn resolve_user_input_answer(
    req: &RequestPermissionParams,
    answer: &str,
) -> Option<RequestPermissionOutcome> {
    extract_user_input_question(req)?;
    if let Some(exact) = req
        .options
        .iter()
        .filter(|o| o.kind != "reject_always")
        .find(|o| o.option_id == answer)
    {
        return Some(RequestPermissionOutcome::Selected {
            option_id: exact.option_id.clone(),
        });
    }
    let matching: Vec<&str> = req
        .options
        .iter()
        .filter(|o| o.kind != "reject_always")
        .filter(|o| {
            let lbl = o.name.trim();
            let shown = if lbl.is_empty() {
                bound_question_text(&o.option_id, QUESTION_LABEL_LIMIT)
            } else {
                bound_question_text(lbl, QUESTION_LABEL_LIMIT)
            };
            shown == answer
        })
        .map(|o| o.option_id.as_str())
        .collect();
    if matching.len() == 1 {
        Some(RequestPermissionOutcome::Selected {
            option_id: matching[0].to_owned(),
        })
    } else {
        None
    }
}

/// Extracts and normalizes Antigravity's `ask_question` JSON-schema elicitation form:
/// sorts `q1, q10, q2` numerically, restores `Question N` headers from field titles,
/// and folds `qN_other` into `allow_custom_answer` for both single and multi-select.
#[must_use]
pub fn extract_elicitation_form(
    requested_schema: Option<&Value>,
) -> Option<NormalizedElicitationForm> {
    let props = requested_schema?
        .as_object()?
        .get("properties")?
        .as_object()?;
    let mut questions = Vec::new();
    let mut multi_select_values = BTreeMap::new();
    let mut folded_other_fields = BTreeMap::new();

    let mut other_suffix_keys = HashSet::new();
    for (k, v) in props {
        if let Some(base) = k.strip_suffix("_other")
            && props.contains_key(base)
            && is_other_text_schema(v)
        {
            folded_other_fields.insert(base.to_owned(), k.clone());
            other_suffix_keys.insert(k.clone());
        }
    }

    for (id, field_val) in props {
        if other_suffix_keys.contains(id) {
            continue;
        }
        let Some(field) = field_val.as_object() else {
            continue;
        };
        let (multi_select, choices) = parse_schema_choices(field);
        if multi_select {
            let valid: HashSet<String> = choices.iter().map(|c| c.value.clone()).collect();
            multi_select_values.insert(id.clone(), valid);
        }
        let title = field
            .get("title")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        let desc = field
            .get("description")
            .and_then(Value::as_str)
            .map_or("", str::trim);
        let prompt = if !desc.is_empty() {
            desc.to_owned()
        } else if !title.is_empty() {
            title.to_owned()
        } else {
            id.clone()
        };
        questions.push(NormalizedQuestion {
            id: id.clone(),
            header: if title.is_empty() {
                id.clone()
            } else {
                title.to_owned()
            },
            question: bound_question_text(&prompt, TOOL_TEXT_LIMIT),
            multi_select,
            allow_custom_answer: folded_other_fields.contains_key(id),
            options: choices,
        });
    }

    if questions.is_empty() {
        return None;
    }
    if questions.iter().all(|q| parse_q_index(&q.id).is_some()) {
        questions.sort_by_key(|q| parse_q_index(&q.id).unwrap_or(usize::MAX));
    }
    for (idx, q) in questions.iter_mut().enumerate() {
        if parse_q_index(&q.id).is_some() {
            q.header = format!("Question {}", idx + 1);
            if let Some(field) = props.get(&q.id).and_then(Value::as_object)
                && field
                    .get("description")
                    .and_then(Value::as_str)
                    .is_none_or(|d| d.trim().is_empty())
                && let Some(title) = field.get("title").and_then(Value::as_str)
                && !title.trim().is_empty()
            {
                q.question = bound_question_text(title.trim(), TOOL_TEXT_LIMIT);
            }
        }
    }

    Some(NormalizedElicitationForm {
        questions,
        multi_select_values,
        folded_other_fields,
    })
}

/// Converts UI answers (`question_id -> list of strings or custom text`) back into
/// ACP's JSON-schema `elicitation/create` `accept` payload with `qN_other` populated.
#[must_use]
pub fn resolve_elicitation_answers(
    form: &NormalizedElicitationForm,
    answers: &BTreeMap<String, Vec<String>>,
) -> ElicitationResponse {
    if answers.is_empty() {
        return ElicitationResponse {
            action: ElicitationAction::Cancel,
            content: None,
        };
    }
    let mut payload = Map::new();
    for q in &form.questions {
        let Some(vals) = answers.get(&q.id) else {
            continue;
        };
        let valid_choices: HashSet<&str> = q.options.iter().map(|o| o.value.as_str()).collect();
        if q.multi_select || form.multi_select_values.contains_key(&q.id) {
            let selected: Vec<Value> = vals
                .iter()
                .filter(|v| valid_choices.contains(v.as_str()))
                .cloned()
                .map(Value::String)
                .collect();
            let extra: Vec<&str> = vals
                .iter()
                .map(String::as_str)
                .filter(|v| !valid_choices.contains(*v))
                .collect();
            if !selected.is_empty() {
                payload.insert(q.id.clone(), Value::Array(selected));
            }
            if !extra.is_empty()
                && let Some(other_key) = form.folded_other_fields.get(&q.id)
            {
                payload.insert(other_key.clone(), Value::String(extra.join("\n")));
            }
        } else if let Some(first) = vals.first() {
            if valid_choices.is_empty() || valid_choices.contains(first.as_str()) {
                payload.insert(q.id.clone(), Value::String(first.clone()));
            } else if let Some(other_key) = form.folded_other_fields.get(&q.id) {
                payload.insert(other_key.clone(), Value::String(vals.join("\n")));
            }
        }
    }
    if payload.is_empty() {
        ElicitationResponse {
            action: ElicitationAction::Cancel,
            content: None,
        }
    } else {
        ElicitationResponse {
            action: ElicitationAction::Accept,
            content: Some(Value::Object(payload)),
        }
    }
}

fn is_other_text_schema(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.get("type").and_then(Value::as_str) == Some("string")
        && obj.get("title").and_then(Value::as_str) == Some("Other")
}

fn parse_schema_choices(field: &Map<String, Value>) -> (bool, Vec<QuestionChoice>) {
    let is_array = field.get("type").and_then(Value::as_str) == Some("array");
    let enum_vals = if is_array {
        field
            .get("items")
            .and_then(Value::as_object)
            .and_then(|items| items.get("enum"))
            .and_then(Value::as_array)
    } else {
        field.get("enum").and_then(Value::as_array)
    };
    let choices = enum_vals
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| QuestionChoice {
                    value: s.to_owned(),
                    label: s.to_owned(),
                    description: s.to_owned(),
                })
                .collect()
        })
        .unwrap_or_default();
    (is_array, choices)
}

fn parse_q_index(id: &str) -> Option<usize> {
    let digits = id.strip_prefix('q')?;
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

fn bound_question_text(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let prefix: String = text.chars().take(limit.saturating_sub(3)).collect();
    format!("{prefix}...")
}

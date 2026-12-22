//! Non-destructive hybrid session handoff (`/handoff`).
//!
//! Summarizes an existing session using strictly its own model, thinking
//! variant, and active credential (never walking fallback chains and never
//! mutating or emitting compaction events on the source session).
//!
//! Density levels:
//! - `low`: concise inline checkpoint (zero extra box round-trip).
//! - `mid`: compact core summary inline + 2–3 structured `tree` context boxes.
//! - `max`: compact executive summary inline + 5–6 modular `tree` context boxes.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::Arc;

use escape_llm::LlmMessage;
use escape_store::{MAX_BOX_CHARS, MAX_BOX_KEY_CHARS};
use escape_types::{CompactionLevel, MessageId, ModelRef};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::microcompact_stale_tool_results;
use super::prepare::strip_media_for_compaction;
use super::stream::read_compaction_summary_with_deltas;
use super::types::{CompactionAttempt, CompactionOutcome};

const MAX_DESCRIPTION_CHARS: usize = 180;
const FALLBACK_SUMMARY_CHARS: usize = 900;
const MAX_FALLBACK_BOXES_MID: usize = 4;
const MAX_FALLBACK_BOXES_MAX: usize = 8;

/// Context density chosen by the user for a session handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HandoffLevel {
    /// Minimal inline checkpoint: active goal, decisions, edited files, next step.
    Low,
    /// Balanced handover: concise core summary + structured `tree` boxes.
    Mid,
    /// Comprehensive handover: executive summary + modular `tree` boxes.
    Max,
}

impl HandoffLevel {
    /// Parse a wire or slash-command level token (`low` | `mid` | `max`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" | "min" | "minimal" => Some(Self::Low),
            "mid" | "medium" | "standard" => Some(Self::Mid),
            "max" | "high" | "full" => Some(Self::Max),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Mid => "mid",
            Self::Max => "max",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Mid => "Mid",
            Self::Max => "Max",
        }
    }

    /// Corresponding wire `CompactionLevel` stored on the seeded `compaction` row.
    #[must_use]
    pub const fn compaction_level(self) -> CompactionLevel {
        match self {
            Self::Low => CompactionLevel::Deep,
            Self::Mid => CompactionLevel::Standard,
            Self::Max => CompactionLevel::Light,
        }
    }

    #[must_use]
    pub const fn microcompact_params(self) -> (usize, usize) {
        match self {
            Self::Low => (2, 600),
            Self::Mid => (6, 1_500),
            Self::Max => (14, 5_000),
        }
    }

    #[must_use]
    pub const fn uses_boxes(self) -> bool {
        !matches!(self, Self::Low)
    }
}

/// One structured context box produced by the handoff summarizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffBoxDraft {
    pub key: String,
    pub title: String,
    pub description: String,
    pub content: String,
}

/// Result of summarizing a session for handoff into a brand-new session.
#[derive(Debug, Clone)]
pub struct HandoffSummary {
    /// Concise core handover note placed directly in the new session context.
    pub summary: String,
    /// Structured context boxes to persist under the new session's `tree` scope.
    pub boxes: Vec<HandoffBoxDraft>,
    pub model: ModelRef,
    pub usage: Option<escape_llm::Usage>,
    pub level: HandoffLevel,
    pub mission_state: Value,
}

/// Normalize an arbitrary candidate key into a store-valid `[a-z0-9._-]{1,64}` key.
#[must_use]
pub fn sanitize_box_key(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || matches!(lower, '.' | '_') {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= MAX_BOX_KEY_CHARS {
            break;
        }
    }
    let trimmed = out.trim_matches(['-', '.', '_']).to_owned();
    if trimmed.is_empty() {
        "handoff-context".to_owned()
    } else {
        trimmed
    }
}

/// Produce a unique box key relative to `used`, inserting the final key into `used`.
pub fn unique_box_key(raw: &str, used: &mut BTreeSet<String>) -> String {
    let base = sanitize_box_key(raw);
    if used.insert(base.clone()) {
        return base;
    }
    for index in 2..=999 {
        let suffix = format!("-{index}");
        let max_base = MAX_BOX_KEY_CHARS.saturating_sub(suffix.len());
        let prefix: String = base.chars().take(max_base).collect();
        let candidate = format!("{}{suffix}", prefix.trim_end_matches(['-', '.', '_']));
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    let fallback = format!("handoff-{}", used.len().saturating_add(1));
    used.insert(fallback.clone());
    fallback
}

fn clean_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max_chars).collect()
}

fn clamp_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut clipped: String = trimmed.chars().take(max_chars.saturating_sub(18)).collect();
    clipped.push_str("\n\n[truncated]");
    clipped
}

fn extract_tag_body<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let rest = &text[start..];
    let end = rest.find(&close)?;
    Some(rest[..end].trim())
}

fn parse_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let pos = attrs.find(&needle)?;
    let after = attrs[pos + needle.len()..].trim_start();
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let value_start = quote.len_utf8();
    let rest = &after[value_start..];
    let end = rest.find(quote)?;
    Some(rest[..end].trim().to_owned())
}

fn humanize_key(key: &str) -> String {
    key.split(['-', '_', '.'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_box_tags(raw: &str, used: &mut BTreeSet<String>) -> Vec<HandoffBoxDraft> {
    let mut out = Vec::new();
    let mut cursor = raw;
    while let Some(rel_start) = cursor.find("<box ") {
        let after_tag = &cursor[rel_start + 5..];
        let Some(open_end) = after_tag.find('>') else {
            break;
        };
        let attrs = &after_tag[..open_end];
        let body_start = &after_tag[open_end + 1..];
        let Some(close_pos) = body_start.find("</box>") else {
            break;
        };
        let body = clamp_chars(&body_start[..close_pos], MAX_BOX_CHARS);
        cursor = &body_start[close_pos + 6..];
        if body.is_empty() {
            continue;
        }
        let raw_key = parse_attr(attrs, "key").unwrap_or_else(|| "handoff-context".to_owned());
        let key = unique_box_key(&raw_key, used);
        let title = parse_attr(attrs, "title")
            .filter(|t| !t.is_empty())
            .map_or_else(|| humanize_key(&key), |t| clean_single_line(&t, 96));
        let description = parse_attr(attrs, "description")
            .filter(|d| !d.is_empty())
            .map_or_else(
                || clean_single_line(&body, MAX_DESCRIPTION_CHARS),
                |d| clean_single_line(&d, MAX_DESCRIPTION_CHARS),
            );
        out.push(HandoffBoxDraft {
            key,
            title,
            description,
            content: body,
        });
    }
    out
}

fn split_markdown_sections(raw: &str) -> (String, Vec<(String, String)>) {
    let mut preamble = Vec::new();
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in raw.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            let title = heading.trim();
            if !title.is_empty() {
                sections.push((title.to_owned(), Vec::new()));
                continue;
            }
        }
        if let Some((_, lines)) = sections.last_mut() {
            lines.push(line.to_owned());
        } else {
            preamble.push(line.to_owned());
        }
    }
    let mapped = sections
        .into_iter()
        .filter_map(|(title, lines)| {
            let body = lines.join("\n").trim().to_owned();
            (!body.is_empty()).then_some((title, body))
        })
        .collect();
    (preamble.join("\n").trim().to_owned(), mapped)
}

fn fallback_boxes_from_markdown(
    raw: &str,
    max_boxes: usize,
    used: &mut BTreeSet<String>,
) -> (String, Vec<HandoffBoxDraft>) {
    let (preamble, sections) = split_markdown_sections(raw);
    if sections.len() < 2 {
        let key = unique_box_key("handoff-context", used);
        let content = clamp_chars(raw, MAX_BOX_CHARS);
        let summary = clean_fallback_summary(raw);
        return (
            summary,
            vec![HandoffBoxDraft {
                key,
                title: "Handoff Context".to_owned(),
                description: clean_single_line(&content, MAX_DESCRIPTION_CHARS),
                content,
            }],
        );
    }

    let mut boxes = Vec::new();
    let keep_individual = sections.len().min(max_boxes.saturating_sub(1));
    for (title, body) in sections.iter().take(keep_individual) {
        let raw_key = format!("handoff-{title}");
        let key = unique_box_key(&raw_key, used);
        let content = clamp_chars(&format!("## {title}\n\n{body}"), MAX_BOX_CHARS);
        boxes.push(HandoffBoxDraft {
            key,
            title: clean_single_line(title, 96),
            description: clean_single_line(body, MAX_DESCRIPTION_CHARS),
            content,
        });
    }
    if sections.len() > keep_individual {
        let merged = sections[keep_individual..]
            .iter()
            .map(|(title, body)| format!("## {title}\n\n{body}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let key = unique_box_key("handoff-extra", used);
        boxes.push(HandoffBoxDraft {
            key,
            title: "Additional Context".to_owned(),
            description: clean_single_line(&merged, MAX_DESCRIPTION_CHARS),
            content: clamp_chars(&merged, MAX_BOX_CHARS),
        });
    }
    let summary = if preamble.is_empty() {
        synthesize_summary_from_boxes(&boxes)
    } else {
        clean_fallback_summary(&preamble)
    };
    (summary, boxes)
}

fn clean_fallback_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= FALLBACK_SUMMARY_CHARS {
        return trimmed.to_owned();
    }
    let clipped: String = trimmed.chars().take(FALLBACK_SUMMARY_CHARS).collect();
    let cutoff = clipped
        .rfind("\n\n")
        .or_else(|| clipped.rfind('\n'))
        .unwrap_or(clipped.len());
    format!("{}…", clipped[..cutoff].trim_end())
}

fn synthesize_summary_from_boxes(boxes: &[HandoffBoxDraft]) -> String {
    let mut text = String::from(
        "Session context was partitioned into tree-scoped context boxes. Read the relevant \
         entries with `box_read` before continuing:",
    );
    for entry in boxes {
        let _ = write!(text, "\n- `{}`: {}", entry.key, entry.description);
    }
    text
}

/// Parse the LLM output into `(inline_core_summary, structured_boxes)`.
///
/// Always succeeds cleanly: if a model omits XML tags on `mid`/`max`, the
/// response is deterministically organized into valid `tree` context boxes so
/// the hybrid contract still holds.
#[must_use]
pub fn parse_handoff_output(raw: &str, level: HandoffLevel) -> (String, Vec<HandoffBoxDraft>) {
    let trimmed = raw.trim();
    if !level.uses_boxes() {
        let summary = extract_tag_body(trimmed, "handoff-summary")
            .unwrap_or(trimmed)
            .to_owned();
        return (summary, Vec::new());
    }
    let mut used = BTreeSet::new();
    let summary_tag = extract_tag_body(trimmed, "handoff-summary")
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let boxes = parse_box_tags(trimmed, &mut used);
    if !boxes.is_empty() {
        let summary = summary_tag.unwrap_or_else(|| synthesize_summary_from_boxes(&boxes));
        return (summary, boxes);
    }
    let max_boxes = match level {
        HandoffLevel::Low => 0,
        HandoffLevel::Mid => MAX_FALLBACK_BOXES_MID,
        HandoffLevel::Max => MAX_FALLBACK_BOXES_MAX,
    };
    if let Some(summary) = summary_tag {
        let body_stripped =
            trimmed.replace(&format!("<handoff-summary>{summary}</handoff-summary>"), "");
        let rest = body_stripped.trim();
        if !rest.is_empty() {
            let (_, fallback_boxes) = fallback_boxes_from_markdown(rest, max_boxes, &mut used);
            return (summary, fallback_boxes);
        }
    }
    fallback_boxes_from_markdown(trimmed, max_boxes, &mut used)
}

#[must_use]
pub fn handoff_summary_instruction(
    level: HandoffLevel,
    box_index: &str,
    note: Option<&str>,
    mission_state: Option<&Value>,
) -> String {
    let format_guidance = match level {
        HandoffLevel::Low => {
            "Handoff context level: LOW (minimal inline checkpoint, ~500-900 tokens).\n\
             Output ONLY the concise handover directly inside `<handoff-summary>...</handoff-summary>` \
             with: Active Goal, Final Decisions, Modified Files, Current Status, and Exact Next Step. \
             Do NOT emit `<box>` blocks."
        }
        HandoffLevel::Mid => {
            "Handoff context level: MID (hybrid: compact core note + 2-3 `tree` context boxes).\n\
             Write a concise executive handover (200-400 tokens: active goal, hard constraints, \
             current status, immediate next step) inside `<handoff-summary>...</handoff-summary>`, \
             then place detailed context in structured `<box>` tags (lowercase `[a-z0-9._-]` keys, \
             short single-line descriptions, rich Markdown bodies):\n\
             <box key=\"handoff-decisions\" title=\"Decisions & Modified Files\" description=\"Key choices, invariants, and touched paths\">...</box>\n\
             <box key=\"handoff-progress\" title=\"Progress & Verification\" description=\"Completed work and latest build/test status\">...</box>\n\
             <box key=\"handoff-next\" title=\"Open Work & Next Steps\" description=\"Remaining tasks, risks, and ordered continuation plan\">...</box>"
        }
        HandoffLevel::Max => {
            "Handoff context level: MAX (hybrid: executive core note + 5-6 modular `tree` context boxes).\n\
             Keep `<handoff-summary>...</handoff-summary>` crisp (250-450 tokens: active goal, red \
             lines/constraints, current status, and immediate next action) — do NOT dump raw file \
             lists or long logs there. Put full engineering continuity into modular `<box>` blocks \
             (lowercase `[a-z0-9._-]` keys, concise single-line descriptions):\n\
             <box key=\"handoff-state\" title=\"State & Constraints\" description=\"Goal, hard constraints, phase matrix, active IDs and flags\">...</box>\n\
             <box key=\"handoff-architecture\" title=\"Architecture & Invariants\" description=\"Design decisions, contracts, and data flows\">...</box>\n\
             <box key=\"handoff-files\" title=\"File Inventory\" description=\"Modified and inspected files with exact symbols and line refs\">...</box>\n\
             <box key=\"handoff-errors\" title=\"Errors & Rejected Approaches\" description=\"Exact failures, root causes, fixes, and dead ends not to repeat\">...</box>\n\
             <box key=\"handoff-verification\" title=\"Verification & Gaps\" description=\"Commands run, pass/fail counts, and unverified areas\">...</box>\n\
             <box key=\"handoff-next-steps\" title=\"Next Steps & Risks\" description=\"Ordered continuation plan, dependencies, and open questions\">...</box>"
        }
    };
    let mut instruction = format!(
        "{}\n\nYou are handing off this session to a brand-new clean session written by your \
         successor agent. Write in the same primary language as the user's conversation. Do not \
         call tools, do not invent facts/paths/test results, and NEVER include API keys, tokens, \
         or credentials.\n\n{format_guidance}",
        crate::compaction::summary_prompt(None)
    );
    if let Some(note) = note.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = write!(instruction, "\n\nUser focus note for this handoff: {note}");
    }
    if !box_index.is_empty() {
        let _ = write!(
            instruction,
            "\n\nExisting durable context boxes in the source session tree (reference their keys \
             instead of copying large stable bodies verbatim):\n{box_index}"
        );
    }
    if let Some(state) = mission_state
        && state.get("goal").is_some()
        && let Ok(json) = serde_json::to_string(state)
    {
        let _ = write!(
            instruction,
            "\n\nTyped mission state snapshot (preserve invariants accurately):\n\
             <mission-state>\n{json}\n</mission-state>"
        );
    }
    instruction
}

impl Runtime {
    async fn build_handoff_prompt(
        &self,
        session_id: &str,
        level: HandoffLevel,
        note: Option<&str>,
        context: &[LlmMessage],
    ) -> Result<(Vec<LlmMessage>, Value), RuntimeError> {
        let root_id = self
            .inner
            .config
            .store
            .session_node(session_id)
            .await?
            .map_or_else(|| session_id.to_owned(), |node| node.root_id);
        let box_index = match self.box_index_rows_for(&root_id, session_id).await {
            Ok(rows) => crate::context_box::render_box_index(
                &root_id,
                &rows,
                crate::context_box::BOX_INDEX_MAX,
            ),
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    %error,
                    "could not render box index for handoff summary"
                );
                String::new()
            }
        };
        let mission_state = self.compaction_mission_state(session_id).await;
        let instruction =
            handoff_summary_instruction(level, &box_index, note, Some(&mission_state));
        let (micro_keep_recent, micro_min_chars) = level.microcompact_params();
        let mut messages =
            microcompact_stale_tool_results(context, micro_keep_recent, micro_min_chars);
        strip_media_for_compaction(&mut messages);
        messages.push(LlmMessage::user(instruction));
        Ok((messages, mission_state))
    }

    /// Summarize `session_id` into a core handover summary plus level-appropriate
    /// structured context boxes using strictly the session's current model and
    /// thinking variant (or `model_override` from the active composer).
    /// Never mutates the source session, emits events on it, or walks fallback chains.
    pub async fn summarize_for_handoff(
        &self,
        session_id: &str,
        level: HandoffLevel,
        note: Option<&str>,
        model_override: Option<ModelRef>,
    ) -> Result<HandoffSummary, RuntimeError> {
        let raw_session = self
            .inner
            .config
            .store
            .get_session(session_id)
            .await?
            .ok_or_else(|| RuntimeError::SessionNotFound(session_id.to_owned()))?;
        let mut info = Self::parse_session(&raw_session)?;
        if let Some(override_model) = model_override {
            info.model = Some(override_model);
        }
        let directory = raw_session
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let context = self.load_context(session_id).await?;
        if context.is_empty() {
            return Err(RuntimeError::Config(
                "session has no messages to summarize".to_owned(),
            ));
        }
        let mut turn = self.resolve_turn_with_tools(&info, &directory, false)?;
        turn.system = crate::prompt::system_parts(
            turn.agent_system.as_deref(),
            &turn.tool_names,
            &turn.directory,
        );
        let (messages, mission_state) = self
            .build_handoff_prompt(session_id, level, note, &context)
            .await?;

        let cancel = Arc::new(CancelToken::new());
        let input_id = MessageId::new();
        let attempt = CompactionAttempt {
            session: session_id,
            turn: &turn,
            model: &turn.model,
            context: &context,
            messages: &messages,
            system: &turn.system,
            cancel: &cancel,
            input_id: &input_id,
        };
        let outcome = if let Some(hook) = self.harness_turn().filter(|h| h.handles(&turn.model_ref))
        {
            self.compaction_harness_attempt(&attempt, &turn.model_ref, hook)
                .await
        } else {
            match self.open_compaction_stream(&attempt).await {
                Ok((stream, credential)) => {
                    read_compaction_summary_with_deltas(
                        self,
                        stream,
                        session_id,
                        &turn.directory,
                        &input_id,
                        &cancel,
                        credential,
                        false,
                    )
                    .await
                }
                Err(outcome) => *outcome,
            }
        };

        match outcome {
            CompactionOutcome::Produced {
                summary: raw,
                usage,
            } => {
                let (summary, boxes) = parse_handoff_output(&raw, level);
                Ok(HandoffSummary {
                    summary,
                    boxes,
                    model: turn.model_ref,
                    usage,
                    level,
                    mission_state,
                })
            }
            CompactionOutcome::Truncated { .. } => Err(RuntimeError::Config(
                "handoff summary reached output token limit".to_owned(),
            )),
            CompactionOutcome::Empty => {
                Err(RuntimeError::Config("handoff summary was empty".to_owned()))
            }
            CompactionOutcome::Cancelled => Err(RuntimeError::Cancelled),
            CompactionOutcome::Failed(failure) => {
                self.mark_compaction_key(
                    &turn.model.provider.id,
                    failure.credential.as_ref(),
                    &failure.error,
                );
                Err(RuntimeError::Llm(failure.error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_level_parses_aliases_and_maps_compaction_levels() {
        assert_eq!(HandoffLevel::parse("low"), Some(HandoffLevel::Low));
        assert_eq!(HandoffLevel::parse("minimal"), Some(HandoffLevel::Low));
        assert_eq!(HandoffLevel::parse("MID"), Some(HandoffLevel::Mid));
        assert_eq!(HandoffLevel::parse("medium"), Some(HandoffLevel::Mid));
        assert_eq!(HandoffLevel::parse("max"), Some(HandoffLevel::Max));
        assert_eq!(HandoffLevel::parse("full"), Some(HandoffLevel::Max));
        assert_eq!(HandoffLevel::parse("ultra"), None);

        assert!(!HandoffLevel::Low.uses_boxes());
        assert!(HandoffLevel::Mid.uses_boxes());
        assert!(HandoffLevel::Max.uses_boxes());
        assert_eq!(HandoffLevel::Low.compaction_level(), CompactionLevel::Deep);
        assert_eq!(
            HandoffLevel::Mid.compaction_level(),
            CompactionLevel::Standard
        );
        assert_eq!(HandoffLevel::Max.compaction_level(), CompactionLevel::Light);
    }

    #[test]
    fn sanitize_and_unique_box_keys_enforce_store_rules() {
        assert_eq!(
            sanitize_box_key("Handoff/Files Inventory!"),
            "handoff-files-inventory"
        );
        assert_eq!(sanitize_box_key("///"), "handoff-context");
        let long = "a".repeat(100);
        assert_eq!(sanitize_box_key(&long).len(), MAX_BOX_KEY_CHARS);

        let mut used = BTreeSet::new();
        assert_eq!(unique_box_key("handoff-files", &mut used), "handoff-files");
        assert_eq!(
            unique_box_key("handoff-files", &mut used),
            "handoff-files-2"
        );
    }

    #[test]
    fn parses_xml_summary_and_boxes_including_code_and_quotes() {
        let raw = r#"
<handoff-summary>
Goal: Finish phase 2. Keep strict offline tests.
</handoff-summary>
<box key="handoff/state" title="State & Constraints" description="Goal and phase matrix">
- Phase 1 done
- Constraint: `x = "quoted"`
</box>
<box key="handoff/state" title="Errors" description="Dead ends">
```rust
let msg = "boom";
```
</box>
"#;
        let (summary, boxes) = parse_handoff_output(raw, HandoffLevel::Max);
        assert_eq!(summary, "Goal: Finish phase 2. Keep strict offline tests.");
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].key, "handoff-state");
        assert_eq!(boxes[0].title, "State & Constraints");
        assert!(boxes[0].content.contains("`x = \"quoted\"`"));
        assert_eq!(boxes[1].key, "handoff-state-2");
        assert!(boxes[1].content.contains("let msg = \"boom\";"));
    }

    #[test]
    fn falls_back_to_markdown_sections_for_mid_and_max_and_inline_for_low() {
        let md = "Executive line.\n\n## Goal\nFinish migration.\n\n## Files\n- a.rs\n\n## Tests\nAll green.";
        let (low_summary, low_boxes) = parse_handoff_output(md, HandoffLevel::Low);
        assert!(low_boxes.is_empty());
        assert!(low_summary.contains("Finish migration."));

        let (max_summary, max_boxes) = parse_handoff_output(md, HandoffLevel::Max);
        assert_eq!(max_summary, "Executive line.");
        assert_eq!(max_boxes.len(), 3);
        assert_eq!(max_boxes[0].key, "handoff-goal");
        assert_eq!(max_boxes[1].key, "handoff-files");
        assert_eq!(max_boxes[2].key, "handoff-tests");
    }

    #[test]
    fn handoff_instruction_scales_guidance_and_attaches_focus_note() {
        let low = handoff_summary_instruction(HandoffLevel::Low, "", None, None);
        let mid = handoff_summary_instruction(HandoffLevel::Mid, "", Some("Focus on tests"), None);
        let max = handoff_summary_instruction(HandoffLevel::Max, "- box/a: spec", None, None);

        assert!(low.contains("LOW (minimal inline checkpoint"));
        assert!(mid.contains("MID (hybrid"));
        assert!(mid.contains("Focus on tests"));
        assert!(max.contains("MAX (hybrid"));
        assert!(max.contains("handoff-errors"));
        assert!(max.contains("box/a: spec"));
    }
}

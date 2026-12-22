use std::fmt::Write;

use escape_llm::LlmMessage;
use escape_types::CompactionLevel;
use serde_json::json;

/// Build the compaction summary instruction, including the preservation
/// guidance required by `docs/29-step-budget.md`.
///
/// A compaction must not silently drop the state the step-budget decision and
/// the next turn depend on: the selected model/variant, tool state (pending and
/// cancelled calls, lanes, diagnostics), open goals (id/status/criteria/next
/// step) and the exact `keepID` boundary with its reason/threshold context. The
/// boundary is only named when one was computed; the overflow retry passes no
/// keep ID because it rebuilds a shortened context.
pub(super) fn compaction_summary_instruction(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
) -> String {
    compaction_summary_instruction_with_note(keep_id, reason, keep_tokens, box_index, None)
}

pub(super) fn compaction_summary_instruction_with_note(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
    note: Option<&str>,
) -> String {
    compaction_summary_instruction_with_options(
        keep_id,
        reason,
        keep_tokens,
        box_index,
        note,
        CompactionLevel::Standard,
    )
}

/// Compaction request instruction with the typed mission state block attached.
///
/// The block comes from the durable mission ledger/checkpoint state (never from
/// summary prose) and is rendered after the preservation guidance and box
/// index so the summarizer keeps goal, constraints, plan DAG, capability
/// profile, budget remaining, repo snapshots/unverified state, checkpoints,
/// open waits/jobs/children and watermarks intact.
pub(super) fn compaction_summary_instruction_with_mission_state(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
    note: Option<&str>,
    level: CompactionLevel,
    mission_state: Option<&serde_json::Value>,
) -> String {
    let mut instruction = compaction_summary_instruction_with_options(
        keep_id,
        reason,
        keep_tokens,
        box_index,
        note,
        level,
    );
    if let Some(state) = mission_state
        && let Ok(json) = serde_json::to_string(state)
    {
        let _ = write!(
            instruction,
            "\n\nDurable mission state (typed ledger snapshot; preserve goal, constraints, plan \
             DAG, capability profile, budget remaining, repo snapshots/unverified state, \
             checkpoints, open waits/jobs/children and inbox/outbox watermarks without \
             inventing changes):\n<mission-state>\n{json}\n</mission-state>"
        );
    }
    instruction
}

pub(super) fn compaction_summary_instruction_with_options(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
    note: Option<&str>,
    level: CompactionLevel,
) -> String {
    let mut instruction = format!(
        "{}\n\nPreserve across this compaction: the selected model and variant; tool state \
         (pending and cancelled calls, lanes and diagnostics); open goals (id, status, criteria \
         and next step); and the exact keepID boundary plus the reason and threshold context that \
         made this compaction necessary. Compaction reason: {reason}; configured keep window: \
         {keep_tokens} tokens.",
        crate::compaction::summary_prompt(None)
    );
    if level != CompactionLevel::Standard {
        let guidance = match level {
            CompactionLevel::Light => {
                "Compaction level: light (1/4) — preserve broad detail and active context while \
                 trimming stale tool output noise."
            }
            CompactionLevel::Standard => "",
            CompactionLevel::Deep => {
                "Compaction level: deep (3/4) — compress aggressively into a dense, minimal \
                 state-and-decision handoff."
            }
            CompactionLevel::Full => {
                "Compaction level: full (4/4) — clean-slate checkpoint; no prior messages remain \
                 verbatim after this summary, so capture every essential invariant concisely."
            }
        };
        let _ = write!(instruction, "\n{guidance}");
    }
    if let Some(note) = note.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = write!(instruction, "\nFocus / handoff note: {note}");
    }
    if let Some(keep_id) = keep_id {
        let _ = write!(instruction, "\nExact keepID: {keep_id}.");
    }
    if !box_index.is_empty() {
        let _ = write!(
            instruction,
            "\n\nDurable context boxes of this session tree. Reference their keys instead of \
             restating stable content; temporary boxes expire now. Load details with `box_read` \
             when needed:\n{box_index}"
        );
    }
    instruction
}

/// Deterministic zero-LLM microcompaction: replaces oversized stale `ToolResult`
/// payloads outside the trailing `keep_recent` messages while preserving message
/// structure and recent outputs verbatim (`docs/30-tos-safe-harness.md`).
pub(in crate::turn) fn microcompact_stale_tool_results(
    context: &[LlmMessage],
    keep_recent: usize,
    min_chars: usize,
) -> Vec<LlmMessage> {
    let cutoff = context.len().saturating_sub(keep_recent);
    let mut out = Vec::with_capacity(context.len());
    for (idx, msg) in context.iter().enumerate() {
        if idx >= cutoff || !matches!(msg.role, escape_llm::Role::Tool) {
            out.push(msg.clone());
            continue;
        }
        let mut modified = false;
        let parts = msg
            .content
            .iter()
            .map(|part| match part {
                escape_llm::ContentPart::ToolResult {
                    tool_call_id,
                    name,
                    content,
                    is_error,
                } if content.len() > min_chars => {
                    modified = true;
                    let tool_label = name.as_deref().unwrap_or("tool");
                    let char_count = content.chars().count();
                    escape_llm::ContentPart::ToolResult {
                        tool_call_id: tool_call_id.clone(),
                        name: name.clone(),
                        content: format!(
                            "[microcompacted stale `{tool_label}` output ({char_count} chars); see recent context/summary]"
                        ),
                        is_error: *is_error,
                    }
                }
                other => other.clone(),
            })
            .collect();
        if modified {
            out.push(LlmMessage::new(msg.role, parts));
        } else {
            out.push(msg.clone());
        }
    }
    out
}

pub(in crate::turn) fn is_context_overflow_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("prompt is too long")
        || lower.contains("context window")
        || lower.contains("too many tokens")
        || lower.contains("input is too long")
        || lower.contains("exceeds the model's maximum context")
}

/// True when a compaction open error should retry on the same candidate with
/// shortened, media-stripped messages (context overflow, payload-size / body
/// read failures, or modality rejections).
pub(super) fn is_compaction_retryable_error(message: &str) -> bool {
    if is_context_overflow_message(message) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("could not read request body")
        || lower.contains("request body too large")
        || lower.contains("payload too large")
        || lower.contains("entity too large")
        || lower.contains("request entity too large")
        || lower.contains("body exceeds")
        || lower.contains("http 413")
        || lower.contains("input modalities")
        || lower.contains("does not support image")
        || lower.contains("does not support pdf")
        || lower.contains("image input")
        || lower.contains("could not process image")
        || lower.contains("invalid image")
}

fn omit_media_part_for_compaction(
    part: &escape_llm::ContentPart,
) -> Option<escape_llm::ContentPart> {
    match part {
        escape_llm::ContentPart::Image { media_type, data } => {
            Some(escape_llm::ContentPart::text(format!(
                "[omitted {media_type} attachment ({} chars) during compaction]",
                data.len()
            )))
        }
        escape_llm::ContentPart::Document {
            media_type, data, ..
        } => Some(escape_llm::ContentPart::text(format!(
            "[omitted {media_type} document ({} chars) during compaction]",
            data.len()
        ))),
        escape_llm::ContentPart::Text { .. }
        | escape_llm::ContentPart::ToolCall { .. }
        | escape_llm::ContentPart::ToolResult { .. } => None,
    }
}

/// Strip inline image and document payloads before sending context to the
/// compaction summarizer so raw multi-MB attachments are omitted on the very
/// first attempt.
pub(super) fn strip_media_for_compaction(messages: &mut [LlmMessage]) {
    for message in messages {
        for part in &mut message.content {
            if let Some(placeholder) = omit_media_part_for_compaction(part) {
                *part = placeholder;
            }
        }
    }
}

/// Mask oversized tool outputs, huge text/tool-call bodies, and inline media
/// when a compaction request itself exceeds the provider's context window.
#[cfg(test)]
pub(in crate::turn) fn shorten_messages_for_compaction(messages: &[LlmMessage]) -> Vec<LlmMessage> {
    shorten_messages_for_compaction_to_limit(messages, 0)
}

/// Middle-out tool-response shedding schedule tried ahead of wholesale
/// oldest-turn dropping on overflow (`[0, 10, 20, 50, 100]%`).
pub(super) const TOOL_SHED_PERCENTAGES: [u32; 5] = [0, 10, 20, 50, 100];

/// Returns the `(leading_end, trailing_start)` interior bounds protecting
/// `messages[0]` (plus any immediately paired `Role::Tool` replies) and the
/// latest message (plus its paired `Assistant(ToolCall)` when the tail is a
/// tool response).
fn protected_bounds(messages: &[LlmMessage]) -> (usize, usize) {
    let mut leading_end = 1_usize.min(messages.len());
    if let Some(first) = messages.first()
        && message_has_tool_call(first)
    {
        while leading_end < messages.len() && messages[leading_end].role == escape_llm::Role::Tool {
            leading_end += 1;
        }
    }
    let mut trailing_start = messages.len().saturating_sub(1);
    if trailing_start >= leading_end && messages[trailing_start].role == escape_llm::Role::Tool {
        while trailing_start > leading_end
            && messages[trailing_start - 1].role == escape_llm::Role::Tool
        {
            trailing_start -= 1;
        }
        if trailing_start > leading_end && message_has_tool_call(&messages[trailing_start - 1]) {
            trailing_start -= 1;
        }
    }
    (leading_end, trailing_start.max(leading_end))
}

fn message_has_tool_call(msg: &LlmMessage) -> bool {
    msg.role == escape_llm::Role::Assistant
        && msg
            .content
            .iter()
            .any(|part| matches!(part, escape_llm::ContentPart::ToolCall { .. }))
}

/// Identifies sheddable logical tool-response ranges `[start, end)` strictly
/// inside the protected head/tail bounds so initial user intent, the latest
/// turn, and `Assistant(ToolCall)` / `Role::Tool` pairing remain intact.
fn sheddable_tool_units(messages: &[LlmMessage]) -> Vec<(usize, usize)> {
    let (leading_end, trailing_start) = protected_bounds(messages);
    let mut units = Vec::new();
    let mut idx = leading_end;
    while idx < trailing_start {
        if message_has_tool_call(&messages[idx]) {
            let mut end = idx + 1;
            while end < trailing_start && messages[end].role == escape_llm::Role::Tool {
                end += 1;
            }
            if end > idx + 1 {
                units.push((idx, end));
                idx = end;
                continue;
            }
        }
        if messages[idx].role == escape_llm::Role::Tool {
            units.push((idx, idx + 1));
        }
        idx += 1;
    }
    units
}

pub(super) fn has_sheddable_tool_responses(messages: &[LlmMessage]) -> bool {
    !sheddable_tool_units(messages).is_empty()
}

/// Drops tool-response exchanges from the middle outward according to
/// `remove_percent`, preserving initial user intent, the latest turn, and
/// `Assistant(ToolCall)` ↔ `Role::Tool` pair safety.
pub(super) fn shed_tool_responses_middle_out(
    messages: &[LlmMessage],
    remove_percent: u32,
) -> Vec<LlmMessage> {
    if remove_percent == 0 {
        return messages.to_vec();
    }
    let units = sheddable_tool_units(messages);
    if units.is_empty() {
        return messages.to_vec();
    }
    let num_to_remove = ((units.len() * remove_percent as usize) / 100)
        .max(1)
        .min(units.len());
    let middle = units.len() / 2;
    let mut remove_mask = vec![false; messages.len()];
    let mut strip_calls = vec![false; messages.len()];
    for step in 0..num_to_remove {
        let offset = step / 2;
        let unit_idx = if step % 2 == 0 {
            if middle + offset < units.len() {
                Some(middle + offset)
            } else {
                middle.checked_sub(offset + 1)
            }
        } else {
            middle.checked_sub(offset + 1)
        };
        let Some(unit_idx) = unit_idx else {
            continue;
        };
        let (start, end) = units[unit_idx];
        if message_has_tool_call(&messages[start]) {
            strip_calls[start] = true;
            for flag in &mut remove_mask[(start + 1)..end] {
                *flag = true;
            }
        } else {
            for flag in &mut remove_mask[start..end] {
                *flag = true;
            }
        }
    }

    let mut out = Vec::with_capacity(messages.len());
    for (idx, msg) in messages.iter().enumerate() {
        if remove_mask[idx] {
            continue;
        }
        if strip_calls[idx] {
            let remaining: Vec<escape_llm::ContentPart> = msg
                .content
                .iter()
                .filter(|part| !matches!(part, escape_llm::ContentPart::ToolCall { .. }))
                .cloned()
                .collect();
            if !remaining.is_empty() {
                out.push(LlmMessage::new(msg.role, remaining));
            }
            continue;
        }
        out.push(msg.clone());
    }
    out
}

pub(in crate::turn) fn shorten_messages_for_compaction_to_limit(
    messages: &[LlmMessage],
    max_input_tokens: u64,
) -> Vec<LlmMessage> {
    const HEAD_CHARS: usize = 1_000;
    const TAIL_CHARS: usize = 500;
    const MAX_TOOL_CHARS: usize = 2_000;
    const MAX_TEXT_CHARS: usize = 12_000;
    const TEXT_HEAD_CHARS: usize = 4_000;
    const TEXT_TAIL_CHARS: usize = 4_000;
    const MAX_TOOL_INPUT_CHARS: usize = 4_000;

    let mut shortened: Vec<LlmMessage> = messages
        .iter()
        .map(|message| {
            let content = message
                .content
                .iter()
                .map(|part| match part {
                    escape_llm::ContentPart::ToolResult {
                        tool_call_id,
                        name,
                        content,
                        is_error,
                    } if content.chars().count() > MAX_TOOL_CHARS => {
                        let total = content.chars().count();
                        let head: String = content.chars().take(HEAD_CHARS).collect();
                        let tail: String = content.chars().skip(total - TAIL_CHARS).collect();
                        let omitted = total.saturating_sub(HEAD_CHARS + TAIL_CHARS);
                        escape_llm::ContentPart::ToolResult {
                            tool_call_id: tool_call_id.clone(),
                            name: name.clone(),
                            content: format!(
                                "{head}\n...[omitted {omitted} chars during compaction]...\n{tail}"
                            ),
                            is_error: *is_error,
                        }
                    }
                    escape_llm::ContentPart::Text { text }
                        if text.chars().count() > MAX_TEXT_CHARS =>
                    {
                        let total = text.chars().count();
                        let head: String = text.chars().take(TEXT_HEAD_CHARS).collect();
                        let tail: String = text.chars().skip(total - TEXT_TAIL_CHARS).collect();
                        let omitted = total.saturating_sub(TEXT_HEAD_CHARS + TEXT_TAIL_CHARS);
                        escape_llm::ContentPart::text(format!(
                            "{head}\n...[omitted {omitted} chars during compaction]...\n{tail}"
                        ))
                    }
                    escape_llm::ContentPart::ToolCall { id, name, input } => {
                        let serialized = serde_json::to_string(input).unwrap_or_default();
                        if serialized.chars().count() > MAX_TOOL_INPUT_CHARS {
                            let preview: String = serialized.chars().take(HEAD_CHARS).collect();
                            escape_llm::ContentPart::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                input: json!({
                                    "_truncated": true,
                                    "_preview": preview,
                                }),
                            }
                        } else {
                            escape_llm::ContentPart::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                            }
                        }
                    }
                    other => omit_media_part_for_compaction(other).unwrap_or_else(|| other.clone()),
                })
                .collect();
            LlmMessage::new(message.role, content)
        })
        .collect();

    if max_input_tokens > 0 && shortened.len() > 3 {
        if escape_llm::estimate_messages_tokens(&shortened) > max_input_tokens
            && has_sheddable_tool_responses(&shortened)
        {
            let mut chosen = None;
            for &remove_percent in &TOOL_SHED_PERCENTAGES[1..] {
                let candidate = shed_tool_responses_middle_out(&shortened, remove_percent);
                let fits = escape_llm::estimate_messages_tokens(&candidate) <= max_input_tokens;
                chosen = Some(candidate);
                if fits {
                    break;
                }
            }
            if let Some(candidate) = chosen {
                shortened = candidate;
            }
        }
        if escape_llm::estimate_messages_tokens(&shortened) > max_input_tokens {
            prune_excess_compaction_turns(&mut shortened, max_input_tokens);
        }
    }
    shortened
}

fn prune_excess_compaction_turns(shortened: &mut Vec<LlmMessage>, max_input_tokens: u64) {
    // Never unlink `shortened[0]` (e.g. an Assistant ToolCall) from its immediately
    // following `Role::Tool` results: start evicting after any leading tool replies.
    let mut drop_at = 1_usize;
    while drop_at < shortened.len() && shortened[drop_at].role == escape_llm::Role::Tool {
        drop_at += 1;
    }
    let mut omitted_turns = 0_usize;
    while shortened.len().saturating_sub(drop_at) >= 3
        && escape_llm::estimate_messages_tokens(shortened) > max_input_tokens
    {
        let dropped = remove_logical_exchange_at(shortened, drop_at);
        if dropped == 0 {
            break;
        }
        omitted_turns = omitted_turns.saturating_add(dropped);
    }
    if omitted_turns > 0 {
        shortened.insert(
            drop_at,
            LlmMessage::user(format!(
                "[{omitted_turns} earlier conversation message(s) omitted to fit the \
                 compaction context limit]"
            )),
        );
    }
}

/// Remove one logical conversation exchange starting at `index`, keeping
/// `Assistant(ToolCall)` paired with its trailing `Role::Tool` results so
/// fallback requests never contain orphaned tool call/result items.
fn remove_logical_exchange_at(messages: &mut Vec<LlmMessage>, index: usize) -> usize {
    if index >= messages.len() {
        return 0;
    }
    let first = messages.remove(index);
    let mut removed = 1usize;
    let had_tool_call = first.role == escape_llm::Role::Assistant
        && first
            .content
            .iter()
            .any(|part| matches!(part, escape_llm::ContentPart::ToolCall { .. }));
    if had_tool_call {
        while index < messages.len() && messages[index].role == escape_llm::Role::Tool {
            messages.remove(index);
            removed = removed.saturating_add(1);
        }
    }
    removed
}

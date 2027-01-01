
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

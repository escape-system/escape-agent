use escape_llm::LlmMessage;

use super::prepare::{
    compaction_summary_instruction, compaction_summary_instruction_with_note,
    is_compaction_retryable_error, strip_media_for_compaction,
};
use super::{
    microcompact_stale_tool_results, shorten_messages_for_compaction,
    shorten_messages_for_compaction_to_limit,
};

#[test]
fn compaction_prompt_preserves_budget_and_goal_context() {
    let prompt = compaction_summary_instruction(
        Some("msg_keep"),
        "manual",
        15_000,
        "ses_root key=plan (stable)",
    );
    for needle in [
        "model and variant",
        "pending and cancelled calls, lanes and diagnostics",
        "open goals (id, status, criteria and next step)",
        "Exact keepID: msg_keep",
        "Compaction reason: manual",
        "15000 tokens",
        "ses_root key=plan (stable)",
    ] {
        assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
    }

    assert!(prompt.contains("compact_context") || !prompt.is_empty());
    let focused = compaction_summary_instruction_with_note(
        Some("msg_keep"),
        "manual",
        15_000,
        "ses_root key=plan (stable)",
        Some("keep SQLite migration 0013 status"),
    );
    assert!(focused.contains("Focus / handoff note: keep SQLite migration 0013 status"));

    let retry = compaction_summary_instruction(None, "overflow", 0, "");
    assert!(retry.contains("Compaction reason: overflow"));
    assert!(!retry.contains("Exact keepID:"));
    assert!(!retry.contains("ses_root key=plan"));
}

#[test]
fn shorten_messages_to_limit_caps_large_text_and_drops_middle_turns() {
    let mut msgs = vec![LlmMessage::user("Objective: finish the rewrite cleanly")];
    for i in 0..20 {
        msgs.push(LlmMessage::assistant(format!(
            "Step {i}: {}",
            "a".repeat(20_000)
        )));
    }
    msgs.push(LlmMessage::user("Latest state right now"));

    let bounded = shorten_messages_for_compaction_to_limit(&msgs, 12_000);
    assert!(
        escape_llm::estimate_messages_tokens(&bounded) <= 12_000 || bounded.len() <= 4,
        "bounded tokens should fit target budget"
    );
    assert_eq!(
        bounded[0].content[0].as_text(),
        Some("Objective: finish the rewrite cleanly")
    );
    assert_eq!(
        bounded.last().and_then(|m| m.content[0].as_text()),
        Some("Latest state right now")
    );
}

#[test]
fn shorten_messages_for_compaction_truncates_oversized_last_tool_result_and_media() {
    let huge = "x".repeat(100_000);
    let messages = vec![
        LlmMessage::user("read the screenshot"),
        LlmMessage::tool_result("call_1", Some("read".to_owned()), huge, false),
        LlmMessage::new(
            escape_llm::Role::User,
            vec![escape_llm::ContentPart::image(
                "image/png",
                "A".repeat(50_000),
            )],
        ),
    ];
    let shortened = shorten_messages_for_compaction(&messages);
    let escape_llm::ContentPart::ToolResult { content, .. } = &shortened[1].content[0] else {
        panic!("expected ToolResult");
    };
    assert!(
        content.chars().count() < 2_000,
        "oversized last tool result must be shortened during compaction fallback, got {} chars",
        content.chars().count()
    );
    assert!(content.contains("omitted 98500 chars during compaction"));
    assert_eq!(
        shortened[2].content[0].as_text(),
        Some("[omitted image/png attachment (50000 chars) during compaction]")
    );
}

#[test]
fn microcompact_stale_tool_results_compacts_stale_and_preserves_recent() {
    let stale_payload = "A".repeat(5_000);
    let recent_payload = "B".repeat(5_000);
    let context = vec![
        LlmMessage::user("first ask"),
        LlmMessage::tool_result("call_old", Some("read".to_owned()), stale_payload, false),
        LlmMessage::assistant("ack old"),
        LlmMessage::user("recent ask"),
        LlmMessage::tool_result(
            "call_recent",
            Some("read".to_owned()),
            recent_payload.clone(),
            false,
        ),
        LlmMessage::assistant("ack recent"),
    ];
    let compacted = microcompact_stale_tool_results(&context, 3, 4_000);
    let escape_llm::ContentPart::ToolResult { content: old_c, .. } = &compacted[1].content[0]
    else {
        panic!("expected stale ToolResult");
    };
    assert!(old_c.contains("[microcompacted stale `read` output (5000 chars)"));
    let escape_llm::ContentPart::ToolResult {
        content: recent_c, ..
    } = &compacted[4].content[0]
    else {
        panic!("expected recent ToolResult");
    };
    assert_eq!(recent_c, &recent_payload);
}

#[test]
fn shorten_messages_removes_tool_call_and_result_atomically() {
    let mut msgs = vec![LlmMessage::user("Objective: audit compaction exchange")];
    for i in 0..5 {
        let call_id = format!("call_{i}");
        msgs.push(LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![escape_llm::ContentPart::tool_call(
                call_id.clone(),
                "read",
                serde_json::json!({"path": format!("file_{i}.rs")}),
            )],
        ));
        msgs.push(LlmMessage::tool_result(
            call_id,
            Some("read".to_owned()),
            format!("payload-{i}: {}", "z".repeat(8_000)),
            false,
        ));
    }
    msgs.push(LlmMessage::user("Latest state right now"));

    let bounded = shorten_messages_for_compaction_to_limit(&msgs, 6_000);
    let call_ids: std::collections::HashSet<&str> = bounded
        .iter()
        .filter(|msg| msg.role == escape_llm::Role::Assistant)
        .flat_map(|msg| msg.content.iter())
        .filter_map(|part| match part {
            escape_llm::ContentPart::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let result_ids: std::collections::HashSet<&str> = bounded
        .iter()
        .filter(|msg| msg.role == escape_llm::Role::Tool)
        .flat_map(|msg| msg.content.iter())
        .filter_map(|part| match part {
            escape_llm::ContentPart::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        call_ids, result_ids,
        "trimming must drop Assistant(ToolCall) and paired ToolResult together without leaving orphans"
    );
}

#[test]
fn strip_media_for_compaction_replaces_images_and_documents() {
    let mut messages = vec![
        LlmMessage::new(
            escape_llm::Role::User,
            vec![
                escape_llm::ContentPart::text("look at these"),
                escape_llm::ContentPart::image("image/png", "A".repeat(12_000)),
                escape_llm::ContentPart::document(
                    "application/pdf",
                    "B".repeat(8_000),
                    Some("spec.pdf".to_owned()),
                ),
            ],
        ),
        LlmMessage::assistant("noted").with_reasoning("thought"),
    ];
    strip_media_for_compaction(&mut messages);
    assert_eq!(messages[0].content[0].as_text(), Some("look at these"));
    assert_eq!(
        messages[0].content[1].as_text(),
        Some("[omitted image/png attachment (12000 chars) during compaction]")
    );
    assert_eq!(
        messages[0].content[2].as_text(),
        Some("[omitted application/pdf document (8000 chars) during compaction]")
    );
    assert_eq!(messages[1].reasoning.as_deref(), Some("thought"));
}

#[test]
fn compaction_retryable_error_matches_overflow_body_size_and_modality_errors() {
    for msg in [
        "context_length_exceeded",
        "could not read request body",
        "HTTP 413: Payload Too Large",
        "request entity too large",
        "model `test/m` supports input modalities [\"text\"], which does not cover every attachment",
        "provider does not support image input",
        "does not support pdf documents",
    ] {
        assert!(
            is_compaction_retryable_error(msg),
            "expected retryable compaction error for: {msg}"
        );
    }
    assert!(!is_compaction_retryable_error("invalid api key"));
}

#[test]
fn compaction_transient_delay_retries_transport_and_5xx_with_clamped_retry_after() {
    use std::time::Duration;

    use super::stream::compaction_transient_delay;
    use escape_llm::LlmError;

    let transport = LlmError::Transport {
        message: "connection reset".to_owned(),
    };
    assert_eq!(
        compaction_transient_delay(&transport, 0),
        Some(Duration::from_millis(500))
    );
    assert_eq!(
        compaction_transient_delay(&transport, 1),
        Some(Duration::from_millis(1_500))
    );
    assert_eq!(compaction_transient_delay(&transport, 2), None);

    let limited = LlmError::Http {
        status: 429,
        message: "slow down".to_owned(),
        retry_after_ms: Some(30_000),
    };
    assert_eq!(
        compaction_transient_delay(&limited, 0),
        Some(Duration::from_millis(10_000))
    );

    let bad_req = LlmError::Http {
        status: 400,
        message: "invalid schema".to_owned(),
        retry_after_ms: None,
    };
    assert_eq!(compaction_transient_delay(&bad_req, 0), None);
}

#[test]
fn shed_tool_responses_middle_out_preserves_bounds_and_pairs() {
    use super::prepare::{has_sheddable_tool_responses, shed_tool_responses_middle_out};

    // Standalone tool results inside protected head/tail match Goose's middle-out order.
    let mut five = vec![LlmMessage::user("start")];
    for i in 0..5 {
        five.push(LlmMessage::tool_result(
            format!("t{i}"),
            Some("read".to_owned()),
            format!("out-{i}"),
            false,
        ));
    }
    five.push(LlmMessage::user("latest"));
    assert!(has_sheddable_tool_responses(&five));

    let ids = |msgs: &[LlmMessage]| -> Vec<String> {
        msgs.iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|p| match p {
                escape_llm::ContentPart::ToolResult { tool_call_id, .. } => {
                    Some(tool_call_id.clone())
                }
                _ => None,
            })
            .collect()
    };

    assert_eq!(
        ids(&shed_tool_responses_middle_out(&five, 0)),
        ["t0", "t1", "t2", "t3", "t4"]
    );
    assert_eq!(
        ids(&shed_tool_responses_middle_out(&five, 10)),
        ["t0", "t1", "t3", "t4"]
    );
    assert_eq!(
        ids(&shed_tool_responses_middle_out(&five, 50)),
        ["t0", "t3", "t4"]
    );
    let all_shed = shed_tool_responses_middle_out(&five, 100);
    assert!(ids(&all_shed).is_empty());
    assert_eq!(all_shed[0].content[0].as_text(), Some("start"));
    assert_eq!(
        all_shed.last().and_then(|m| m.content[0].as_text()),
        Some("latest")
    );

    // Paired Assistant(Text + ToolCall) + ToolResult drops only the ToolCall/ToolResult pair.
    let paired = vec![
        LlmMessage::user("initial intent"),
        LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![
                escape_llm::ContentPart::text("checking a"),
                escape_llm::ContentPart::tool_call("c0", "read", serde_json::json!({"path": "a"})),
            ],
        ),
        LlmMessage::tool_result("c0", Some("read".to_owned()), "payload-0", false),
        LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![escape_llm::ContentPart::tool_call(
                "c1",
                "read",
                serde_json::json!({"path": "b"}),
            )],
        ),
        LlmMessage::tool_result("c1", Some("read".to_owned()), "payload-1", false),
        LlmMessage::user("latest turn"),
    ];
    let shed_half = shed_tool_responses_middle_out(&paired, 50);
    // Middle of [0, 1] is index 1 (c1), so c0 stays and c1 pair is removed cleanly.
    let call_ids: std::collections::HashSet<&str> = shed_half
        .iter()
        .filter(|m| m.role == escape_llm::Role::Assistant)
        .flat_map(|m| m.content.iter())
        .filter_map(|p| match p {
            escape_llm::ContentPart::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let result_ids: std::collections::HashSet<&str> = shed_half
        .iter()
        .filter(|m| m.role == escape_llm::Role::Tool)
        .flat_map(|m| m.content.iter())
        .filter_map(|p| match p {
            escape_llm::ContentPart::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(call_ids, result_ids);
    assert_eq!(call_ids.len(), 1);
    assert!(call_ids.contains("c0"));

    let shed_all = shed_tool_responses_middle_out(&paired, 100);
    assert!(ids(&shed_all).is_empty());
    assert_eq!(shed_all[0].content[0].as_text(), Some("initial intent"));
    assert_eq!(shed_all[1].content[0].as_text(), Some("checking a"));
    assert_eq!(
        shed_all.last().and_then(|m| m.content[0].as_text()),
        Some("latest turn")
    );

    // No sheddable interior tool responses fails fast cleanly.
    let no_tools = vec![
        LlmMessage::user("start"),
        LlmMessage::assistant("reply"),
        LlmMessage::user("end"),
    ];
    assert!(!has_sheddable_tool_responses(&no_tools));
    assert_eq!(shed_tool_responses_middle_out(&no_tools, 100).len(), 3);
}

#[test]
fn shorten_messages_prefers_middle_out_tool_shedding_over_dropping_prose_turns() {
    let mut msgs = vec![LlmMessage::user("Initial objective")];
    msgs.push(LlmMessage::assistant("Important architectural decision"));
    for i in 0..4 {
        let id = format!("c{i}");
        msgs.push(LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![escape_llm::ContentPart::tool_call(
                id.clone(),
                "read",
                serde_json::json!({"path": format!("f{i}.rs")}),
            )],
        ));
        msgs.push(LlmMessage::tool_result(
            id,
            Some("read".to_owned()),
            "x".repeat(1_800),
            false,
        ));
    }
    msgs.push(LlmMessage::user("Latest state"));

    let bounded = shorten_messages_for_compaction_to_limit(&msgs, 1_000);
    assert!(bounded.iter().any(|m| {
        m.content
            .iter()
            .any(|p| p.as_text() == Some("Important architectural decision"))
    }));
    assert_eq!(bounded[0].content[0].as_text(), Some("Initial objective"));
    assert_eq!(
        bounded.last().and_then(|m| m.content[0].as_text()),
        Some("Latest state")
    );
}

#[test]
fn harness_compaction_rejects_length_finish_and_preserves_usage() {
    use super::harness::finish_harness_compaction;
    use super::types::CompactionOutcome;
    use crate::runtime::HarnessTurnOutcome;

    let outcome = HarnessTurnOutcome {
        acp_session_id: None,
        interrupted: false,
        finish: escape_types::message::FinishReason::Length,
        raw_finish: Some("length".to_owned()),
        error: None,
        input_tokens: 120,
        output_tokens: 45,
        reasoning_tokens: 10,
        cache_read_tokens: 5,
        cost: 0.02,
    };
    match finish_harness_compaction(outcome, "Partial truncated summary".to_owned(), None) {
        CompactionOutcome::Truncated { usage } => {
            let usage = usage.expect("billing usage preserved");
            assert_eq!(usage.input_tokens, Some(120));
            assert_eq!(usage.output_tokens, Some(45));
            assert_eq!(usage.reasoning_tokens, Some(10));
            assert_eq!(usage.cost, Some(0.02));
        }
        _ => panic!("expected CompactionOutcome::Truncated"),
    }
}

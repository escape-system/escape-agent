use super::*;
use escape_llm::Role;
use escape_types::ModelRef;
use serde_json::json;

#[test]
fn default_prompt_lists_tools_and_directory() {
    let tools = vec!["read".to_owned(), "shell".to_owned()];
    let prompt = default_system_prompt(&tools, "/work");
    assert!(prompt.contains("read, shell"));
    assert!(prompt.contains("/work"));
    assert!(prompt.contains("expectation"));
}

#[test]
fn delegation_guidance_appears_only_with_the_subagent_tool() {
    let with = default_system_prompt(&["read".to_owned(), "subagent".to_owned()], "/work");
    assert!(with.contains("`subagent`"), "{with}");
    assert!(with.contains("`explore`"), "{with}");
    assert!(with.contains("background: true"), "{with}");
    let without = default_system_prompt(&["read".to_owned()], "/work");
    assert!(!without.contains("`subagent`"), "{without}");
    assert!(!without.contains("background: true"), "{without}");
}

#[test]
fn skill_write_guidance_appears_with_tool() {
    let with = default_system_prompt(&["read".to_owned(), "skill_write".to_owned()], "/work");
    assert!(with.contains("`skill_write`"), "{with}");
    assert!(with.contains("repeatable"), "{with}");
    let without = default_system_prompt(&["read".to_owned()], "/work");
    assert!(!without.contains("`skill_write`"), "{without}");
}

#[test]
fn code_intel_guidance_appears_only_with_the_code_intel_tool() {
    let with = default_system_prompt(&["read".to_owned(), "code_intel".to_owned()], "/work");
    assert!(with.contains("`code_intel`"), "{with}");
    assert!(with.contains("pack_task"), "{with}");
    assert!(with.contains("impact"), "{with}");
    assert!(with.contains("batch"), "{with}");
    let without = default_system_prompt(&["read".to_owned()], "/work");
    assert!(!without.contains("`code_intel`"), "{without}");
    assert!(!without.contains("pack_task"), "{without}");
}

#[test]
fn system_prefix_is_two_parts() {
    let parts = system_parts(Some("custom"), &[], "/work");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], "custom");
    assert!(parts[1].contains("<env>"));
}

#[test]
fn system_prefix_injects_dynamic_capability_routing_for_custom_agent_prompts() {
    let tools = vec![
        "read".to_owned(),
        "box_write".to_owned(),
        "job".to_owned(),
        "code_intel".to_owned(),
        "compact_context".to_owned(),
    ];
    let parts = system_prefix(Some("Custom engineer prompt."), &tools, "/work", true, "");
    assert_eq!(parts.len(), 1);
    let sys = &parts[0];
    assert!(sys.contains("Custom engineer prompt."), "{sys}");
    assert!(
        sys.contains("Available tools: read, box_write, job, code_intel, compact_context"),
        "{sys}"
    );
    assert!(sys.contains("box_*"), "{sys}");
    assert!(sys.contains("<boxes scope=\"project\">"), "{sys}");
    assert!(sys.contains("`job`"), "{sys}");
    assert!(sys.contains("`code_intel`"), "{sys}");
    assert!(sys.contains("`compact_context`"), "{sys}");
    // Absent tools are never advertised.
    assert!(!sys.contains("`subagent`"), "{sys}");
    assert!(!sys.contains("`skill_write`"), "{sys}");
}

#[test]
fn compaction_summary_is_the_context_boundary() {
    let messages = vec![
        json!({"type": "user", "text": "old"}),
        json!({"type": "compaction", "status": "completed", "summary": "handoff"}),
        json!({"type": "user", "text": "new"}),
    ];
    let converted = messages_from_store(&messages);
    assert_eq!(converted.len(), 2);
    assert_eq!(converted[0].content[0].as_text(), Some("handoff"));
    assert_eq!(converted[1].content[0].as_text(), Some("new"));
}

#[test]
fn compaction_keep_id_replays_the_retained_tail() {
    let messages = vec![
        json!({"id": "m1", "type": "user", "text": "old"}),
        json!({"id": "m2", "type": "user", "text": "keep"}),
        json!({"id": "m3", "type": "assistant", "time": {"created": 1, "completed": 2},
                   "content": [{"type": "text", "text": "answer"}]}),
        json!({"id": "c1", "type": "compaction", "status": "completed",
                   "summary": "handoff", "keepID": "m2"}),
        json!({"id": "m4", "type": "user", "text": "new"}),
    ];
    let converted = messages_from_store(&messages);
    let texts: Vec<&str> = converted
        .iter()
        .map(|message| message.content[0].as_text().unwrap_or_default())
        .collect();
    assert_eq!(texts, vec!["handoff", "keep", "answer", "new"]);
}

#[test]
fn assistant_tool_calls_are_replayed_with_results() {
    let messages = vec![json!({
        "type": "assistant",
        "content": [
            {"type": "text", "text": "checking"},
            {"type": "tool", "id": "call_1", "name": "read",
             "state": {"status": "completed", "input": {"path": "a"},
                       "content": [{"type": "text", "text": "body"}]},
             "time": {"created": 1}}
        ]
    })];
    let converted = messages_from_store(&messages);
    assert_eq!(converted.len(), 2);
    assert_eq!(converted[0].role, Role::Assistant);
    assert_eq!(converted[1].role, Role::Tool);
}

#[test]
fn tool_file_data_uri_does_not_inline_base64_into_tool_text_and_emits_image_part() {
    let big_b64 = "A".repeat(120_000);
    let uri = format!("data:image/png;base64,{big_b64}");
    let messages = vec![json!({
        "type": "assistant",
        "content": [
            {"type": "tool", "id": "call_img", "name": "read",
             "state": {
                 "status": "completed",
                 "input": {"filePath": "shot.png"},
                 "content": [{"type": "file", "uri": uri, "mime": "image/png"}]
             },
             "time": {"created": 1}}
        ]
    })];
    let converted = messages_from_store(&messages);
    assert_eq!(converted.len(), 3);
    assert_eq!(converted[0].role, Role::Assistant);
    assert_eq!(converted[1].role, Role::Tool);
    let escape_llm::ContentPart::ToolResult { content, .. } = &converted[1].content[0] else {
        panic!("expected ToolResult part");
    };
    assert!(
        !content.contains(&big_b64),
        "raw base64 must never be inlined into plain-text Role::Tool content"
    );
    assert_eq!(content, "[file image/png: 90000 bytes]");
    assert_eq!(converted[2].role, Role::User);
    assert_eq!(
        converted[2].content,
        vec![escape_llm::ContentPart::image("image/png", big_b64)]
    );
    // Token estimation charges IMAGE_TOKENS (1500), not 30,000+ text tokens.
    let estimated = escape_llm::estimate_messages_tokens(&converted);
    assert!(
        estimated < 2_000,
        "expected image token estimate (< 2000), got {estimated}"
    );
}

#[test]
fn attachment_parts_sniff_image_bytes_and_downgrade_svg_to_text() {
    // `\xff\xd8\xff\xe0\x00\x10JFIF` and `<svg/>` encoded in base64.
    let jpeg_b64 = "/9j/4AAQSkZJRg==";
    let svg_b64 = "PHN2Zy8+";
    let messages = vec![json!({
        "id": "msg_att",
        "type": "user",
        "time": {"created": 1},
        "text": "check these",
        "files": [
            {
                "name": "mislabeled.png",
                "mime": "image/png",
                "data": jpeg_b64,
                "source": {"type": "inline"}
            },
            {
                "name": "logo.svg",
                "mime": "image/svg+xml",
                "data": svg_b64,
                "source": {"type": "inline"}
            }
        ]
    })];
    let converted = messages_from_store(&messages);
    assert_eq!(converted.len(), 1);
    assert_eq!(
        converted[0].content[1],
        escape_llm::ContentPart::image("image/jpeg", jpeg_b64)
    );
    assert!(
        matches!(&converted[0].content[2], escape_llm::ContentPart::Text { text } if text.contains("logo.svg"))
    );
}

#[test]
fn attachment_parts_downgrade_uri_refs_and_empty_payloads_to_text_markers() {
    let messages = vec![json!({
        "id": "msg_uri_refs",
        "type": "user",
        "time": {"created": 1},
        "text": "check refs",
        "files": [
            {
                "mime": "image/png",
                "data": "",
                "source": {"type": "uri", "uri": "file:///foo.png"}
            },
            {
                "name": "spec.pdf",
                "mime": "application/pdf",
                "data": "",
                "source": {"type": "uri", "uri": "media:spec_1"}
            },
            {
                "name": "echo.png",
                "mime": "image/png",
                "data": "file:///echo.png",
                "source": {"type": "uri", "uri": "file:///echo.png"}
            },
            {
                "name": "blank.pdf",
                "mime": "application/pdf",
                "data": "   \r\n ",
                "source": {"type": "inline"}
            }
        ]
    })];
    let converted = messages_from_store(&messages);
    assert_eq!(converted.len(), 1);
    assert_eq!(
        converted[0].content[1].as_text(),
        Some("[file reference unavailable: file:///foo.png (image/png)]")
    );
    assert_eq!(
        converted[0].content[2].as_text(),
        Some("[file reference unavailable: spec.pdf (application/pdf)]")
    );
    assert_eq!(
        converted[0].content[3].as_text(),
        Some("[file reference unavailable: echo.png (image/png)]")
    );
    assert_eq!(
        converted[0].content[4].as_text(),
        Some("[file reference unavailable: blank.pdf (application/pdf)]")
    );
    for part in &converted[0].content {
        assert!(
            !matches!(
                part,
                escape_llm::ContentPart::Image { .. } | escape_llm::ContentPart::Document { .. }
            ),
            "unresolved or empty attachment must never emit Image/Document: {part:?}"
        );
    }
}

#[test]
fn attachment_parts_normalize_nested_uppercase_whitespace_and_downgrade_bad_payloads() {
    // `\xff\xd8\xff\xe0\x00\x10JFIF` encoded as base64 with embedded whitespace.
    let jpeg_b64 = "/9j/4AAQSkZJRg==";
    let nested_jpeg = format!(
        "  DATA:image/png;base64, data:image/jpeg;BASE64, \r\n{}\n\t{}  ",
        &jpeg_b64[..8],
        &jpeg_b64[8..]
    );
    let nested_svg = "data:image/png;base64,data:image/svg+xml;base64,iVBORw0KGgo=";
    let messages = vec![json!({
        "id": "msg_norm",
        "type": "user",
        "time": {"created": 1},
        "text": "normalize these",
        "files": [
            {
                "name": "photo.png",
                "mime": "image/png",
                "data": nested_jpeg,
                "source": {"type": "inline"}
            },
            {
                "name": "bad.png",
                "mime": "image/png",
                "data": "not!valid@base64",
                "source": {"type": "inline"}
            },
            {
                "name": "nested.png",
                "mime": "image/png",
                "data": nested_svg,
                "source": {"type": "inline"}
            },
            {
                "name": "malformed.png",
                "mime": "image/png",
                "data": "data:image/png,abcd",
                "source": {"type": "inline"}
            }
        ]
    })];
    let converted = messages_from_store(&messages);
    assert_eq!(
        converted[0].content[1],
        escape_llm::ContentPart::image("image/jpeg", jpeg_b64)
    );
    assert!(matches!(
        &converted[0].content[2],
        escape_llm::ContentPart::Text { text } if text.contains("bad.png") && text.contains("unavailable")
    ));
    assert!(matches!(
        &converted[0].content[3],
        escape_llm::ContentPart::Text { text } if text.contains("nested.png") && text.contains("SVG")
    ));
    assert!(matches!(
        &converted[0].content[4],
        escape_llm::ContentPart::Text { text } if text.contains("malformed.png") && text.contains(";base64,")
    ));
}

#[test]
fn tool_attachment_parts_normalize_nested_uppercase_and_summarize_without_inlining() {
    let jpeg_b64 = "/9j/4AAQSkZJRg==";
    let nested_jpeg = format!(
        "  DATA:image/png;base64, data:image/jpeg;BASE64, \r\n{}\n\t{}  ",
        &jpeg_b64[..8],
        &jpeg_b64[8..]
    );
    let nested_svg = "data:image/png;base64,data:image/svg+xml;base64,iVBORw0KGgo=";
    let messages = vec![json!({
        "id": "msg_tool_norm",
        "type": "assistant",
        "content": [
            {
                "type": "tool",
                "id": "call_read_media",
                "name": "read",
                "time": {"created": 2},
                "state": {
                    "status": "completed",
                    "input": {"path": "img"},
                    "content": [
                        {"type": "file", "uri": nested_jpeg, "mime": "image/png", "name": "shot.png"},
                        {"type": "file", "uri": nested_svg, "mime": "image/png", "name": "evil.png"},
                        {"type": "file", "uri": "DATA:image/png;base64,not!valid", "mime": "image/png", "name": "corrupt.png"}
                    ]
                }
            }
        ]
    })];
    let converted = messages_from_store(&messages);
    let escape_llm::ContentPart::ToolResult { content, .. } = &converted[1].content[0] else {
        panic!("expected ToolResult");
    };
    assert!(
        !content.contains(jpeg_b64) && !content.contains("DATA:"),
        "tool summary must not inline nested/uppercase DATA URL payloads: {content}"
    );
    assert!(
        content.contains("[file image/png (shot.png): 12 bytes]"),
        "{content}"
    );

    assert_eq!(converted[2].role, Role::User);
    assert_eq!(
        converted[2].content[0],
        escape_llm::ContentPart::image("image/jpeg", jpeg_b64)
    );
    assert!(matches!(
        &converted[2].content[1],
        escape_llm::ContentPart::Text { text } if text.contains("evil.png") && text.contains("SVG")
    ));
    assert!(matches!(
        &converted[2].content[2],
        escape_llm::ContentPart::Text { text } if text.contains("corrupt.png") && text.contains("unavailable")
    ));
}

#[test]
fn model_references_parse_both_shapes() {
    assert_eq!(
        model_ref(&json!("test/alpha#fast")),
        Some(ModelRef {
            provider_id: "test".to_owned(),
            id: "alpha".to_owned(),
            variant: Some("fast".to_owned()),
            credential_id: None,
        })
    );
    assert_eq!(
        model_ref(&json!({"providerID": "test", "id": "alpha"})),
        Some(ModelRef {
            provider_id: "test".to_owned(),
            id: "alpha".to_owned(),
            variant: None,
            credential_id: None,
        })
    );
}

#[test]
fn harness_mechanics_guidance_filters_by_enabled_tools() {
    let shell_tools = vec![
        "shell".to_owned(),
        "subagent".to_owned(),
        "roster".to_owned(),
    ];
    let parts = system_prefix(
        Some("Custom agent prompt"),
        &shell_tools,
        "/tmp/work",
        false,
        "",
    );
    assert!(parts[0].contains("## Harness Mechanics & Consequences"));
    assert!(parts[0].contains("systemctl stop"));
    assert!(parts[0].contains("roster(wait_seconds=..., wait_all=...)"));

    let readonly = vec!["read".to_owned()];
    let ro_parts = system_prefix(Some("Custom readonly"), &readonly, "/tmp/work", false, "");
    assert!(!ro_parts[0].contains("## Harness Mechanics & Consequences"));
    assert!(!ro_parts[0].contains("systemctl stop"));
}

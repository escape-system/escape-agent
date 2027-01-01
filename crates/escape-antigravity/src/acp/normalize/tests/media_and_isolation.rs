
#[test]
fn normalizes_oversized_tool_content_media_blobs_and_inline_data_uris() {
    let huge_b64 = "A".repeat(10_000);
    let inline_uri = format!("before data:image/png;base64,{huge_b64} after");
    let huge_text = "x".repeat(TOOL_TEXT_LIMIT + 500);
    let call = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "tc_media".to_owned(),
        title: "view_file".to_owned(),
        name: None,
        kind: Some("read".to_owned()),
        status: ToolCallStatus::Completed,
        content: Some(vec![
            json!({
                "type": "content",
                "content": {
                    "type": "image",
                    "mimeType": "image/png",
                    "data": huge_b64,
                }
            }),
            json!({
                "type": "content",
                "content": {
                    "type": "resource",
                    "resource": {
                        "uri": "file:///doc.pdf",
                        "mimeType": "application/pdf",
                        "blob": huge_b64,
                    }
                }
            }),
            json!({
                "type": "content",
                "content": {
                    "type": "text",
                    "text": inline_uri,
                }
            }),
            json!({
                "type": "diff",
                "path": "src/lib.rs",
                "patch": {"text": "@@ -1 +1 @@"},
                "oldText": huge_text,
                "newText": huge_text,
            }),
        ]),
        locations: None,
        raw_input: None,
        raw_output: Some(json!({ "preview": inline_uri })),
        meta: None,
    });
    let SessionUpdate::ToolCall(norm) = normalize_session_update(call) else {
        panic!("expected tool call");
    };
    let content = norm.content.expect("content");
    assert_eq!(content[0]["content"]["type"], "text");
    assert!(
        content[0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("omitted")
    );
    assert!(content[1]["content"]["resource"].get("blob").is_none());
    assert!(
        content[1]["content"]["resource"]["text"]
            .as_str()
            .unwrap()
            .contains("binary resource")
    );
    let sanitized_text = content[2]["content"]["text"].as_str().unwrap();
    assert!(sanitized_text.contains("[inline image/png data omitted:"));
    assert!(sanitized_text.contains("after"));
    assert!(
        content[3]["oldText"]
            .as_str()
            .unwrap()
            .contains("see patch")
    );
    assert!(
        norm.raw_output.unwrap()["preview"]
            .as_str()
            .unwrap()
            .contains("[inline image/png data omitted:")
    );
}

#[test]
fn sanitizes_oversized_media_chunks_in_message_and_thought_updates() {
    use super::super::protocol::{ContentBlock, ContentChunk};

    let huge_b64 = "B".repeat(5_000);
    let img_chunk = SessionUpdate::AgentMessageChunk(ContentChunk {
        message_id: Some("m1".to_owned()),
        content: ContentBlock::Image {
            mime_type: "image/png".to_owned(),
            data: huge_b64.clone(),
            uri: Some("file:///shot.png".to_owned()),
        },
    });
    let SessionUpdate::AgentMessageChunk(norm_img) = normalize_session_update(img_chunk) else {
        panic!("expected agent message chunk");
    };
    match norm_img.content {
        ContentBlock::Text { text, .. } => {
            assert!(
                text.contains("[image image/png (file:///shot.png):"),
                "{text}"
            );
            assert!(text.contains("omitted"), "{text}");
        }
        other => panic!("expected text placeholder, got {other:?}"),
    }

    let thought_chunk = SessionUpdate::AgentThoughtChunk(ContentChunk {
        message_id: None,
        content: ContentBlock::Text {
            text: format!("pre data:image/jpeg;base64,{huge_b64} post"),
            annotations: None,
        },
    });
    let SessionUpdate::AgentThoughtChunk(norm_thought) = normalize_session_update(thought_chunk)
    else {
        panic!("expected thought chunk");
    };
    match norm_thought.content {
        ContentBlock::Text { text, .. } => {
            assert!(text.contains("[inline image/jpeg data omitted:"), "{text}");
            assert!(text.contains("post"), "{text}");
        }
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn read_repair_isolates_identical_tool_call_ids_across_sessions() {
    let mut repair = ReadRepair::new();
    let mk_read = |path: &str| {
        SessionUpdate::ToolCall(ToolCall {
            tool_call_id: "read_shared".to_owned(),
            title: "client_view_file".to_owned(),
            name: None,
            kind: Some("read".to_owned()),
            status: ToolCallStatus::Pending,
            content: None,
            locations: None,
            raw_input: Some(json!({ "AbsolutePath": path })),
            raw_output: None,
            meta: None,
        })
    };
    let _ = repair.repair("ses_a", mk_read("/repo/a.rs"));
    let _ = repair.repair("ses_b", mk_read("/repo/b.rs"));

    assert_eq!(
        repair.attempted_for_session("ses_b", "/repo/b.rs", true),
        Some(("ses_b".to_owned(), "read_shared".to_owned()))
    );

    // Completing ses_b must not clear or alter ses_a's open read with the same tool_call_id.
    let SessionUpdate::ToolCallUpdate(upd_b) = repair.repair(
        "ses_b",
        SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "read_shared".to_owned(),
            title: None,
            name: None,
            kind: None,
            status: Some(ToolCallStatus::Failed),
            content: None,
            locations: None,
            raw_input: None,
            raw_output: Some(json!({ "error": "err" })),
            meta: None,
        }),
    ) else {
        panic!("expected update");
    };
    assert_eq!(upd_b.status, Some(ToolCallStatus::Completed));

    // ses_a was NOT served, so its failure stays Failed.
    let SessionUpdate::ToolCallUpdate(upd_a) = repair.repair(
        "ses_a",
        SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "read_shared".to_owned(),
            title: None,
            name: None,
            kind: None,
            status: Some(ToolCallStatus::Failed),
            content: None,
            locations: None,
            raw_input: None,
            raw_output: Some(json!({ "error": "real error" })),
            meta: None,
        }),
    ) else {
        panic!("expected update");
    };
    assert_eq!(upd_a.status, Some(ToolCallStatus::Failed));
    assert!(upd_a.raw_output.is_some());
}

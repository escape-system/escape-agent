use super::*;

#[test]
fn classifies_message_shapes() {
    let request =
        Incoming::parse(r#"{"jsonrpc":"2.0","id":1,"method":"session/prompt"}"#).expect("request");
    assert!(matches!(request, Incoming::Request(_)));
    let notification =
        Incoming::parse(r#"{"jsonrpc":"2.0","method":"session/cancel"}"#).expect("notification");
    assert!(matches!(notification, Incoming::Notification(_)));
    let response = Incoming::parse(r#"{"jsonrpc":"2.0","id":"a","result":{}}"#).expect("response");
    assert!(matches!(response, Incoming::Response(_)));
}

#[test]
fn rejects_malformed_without_panicking() {
    for text in [
        "",
        "null",
        "{}",
        "[]",
        r#"{"jsonrpc":"2.0"}"#,
        r#"{"jsonrpc":"1.0","id":1,"method":"x"}"#,
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":5}"#,
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"x\"",
    ] {
        assert!(Incoming::parse(text).is_err(), "accepted {text:?}");
    }
}

#[test]
fn content_blocks_round_trip() {
    for block in [
        ContentBlock::text("hello"),
        ContentBlock::Image {
            mime_type: "image/png".to_owned(),
            data: "AAAA".to_owned(),
            uri: None,
        },
        ContentBlock::ResourceLink {
            uri: "file:///x.pdf".to_owned(),
            name: "x.pdf".to_owned(),
            mime_type: Some("application/pdf".to_owned()),
            title: None,
            description: None,
            size: Some(10),
        },
    ] {
        let text = serde_json::to_string(&block).expect("serialize");
        let back: ContentBlock = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(block, back);
    }
}

#[test]
fn session_updates_parse_and_preserve_unknown_variants() {
    let chunk: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": "msg_1",
        "content": {"type": "text", "text": "hi"}
    }))
    .expect("chunk");
    assert_eq!(chunk.kind(), "agent_message_chunk");
    match chunk {
        SessionUpdate::AgentMessageChunk(chunk) => {
            assert_eq!(chunk.message_id.as_deref(), Some("msg_1"));
            assert_eq!(chunk.content, ContentBlock::text("hi"));
        }
        other => panic!("unexpected {other:?}"),
    }

    let tool: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call_1",
        "title": "Reading file",
        "kind": "read",
        "status": "in_progress"
    }))
    .expect("tool call");
    match tool {
        SessionUpdate::ToolCall(call) => {
            assert_eq!(call.tool_call_id, "call_1");
            assert_eq!(call.status, ToolCallStatus::InProgress);
        }
        other => panic!("unexpected {other:?}"),
    }

    let future: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "brand_new_variant",
        "payload": 1
    }))
    .expect("unknown");
    assert_eq!(future.kind(), "brand_new_variant");
    assert!(matches!(future, SessionUpdate::Other(_)));

    let usage: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "usage_update",
        "used": 53000,
        "size": 200_000,
        "cost": {"amount": 0.045, "currency": "USD"},
        "outputTokens": 1240,
        "reasoningTokens": 310,
        "cacheRead": 4096
    }))
    .expect("usage");
    match usage {
        SessionUpdate::Usage(ref usage) => {
            assert_eq!(usage.used, 53_000);
            assert_eq!(usage.size, 200_000);
            assert_eq!(usage.cost.as_ref().expect("cost").currency, "USD");
            assert_eq!(usage.extra["outputTokens"], 1240);
            assert_eq!(usage.extra["reasoningTokens"], 310);
            assert_eq!(usage.extra["cacheRead"], 4096);
            let encoded = serde_json::to_value(usage).expect("re-serialize usage");
            assert_eq!(encoded["outputTokens"], 1240);
            assert_eq!(encoded["reasoningTokens"], 310);
            assert_eq!(encoded["cacheRead"], 4096);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn unknown_tool_status_is_preserved() {
    let status: ToolCallStatus =
        serde_json::from_value(serde_json::json!("queued")).expect("unknown status");
    assert_eq!(status, ToolCallStatus::Unknown("queued".to_owned()));
    assert_eq!(status.as_str(), "queued");
}

#[test]
fn permission_options_fail_closed() {
    let params = RequestPermissionParams {
        session_id: "s".to_owned(),
        tool_call: ToolCallUpdate {
            tool_call_id: "call".to_owned(),
            title: None,
            name: None,
            kind: None,
            status: None,
            content: None,
            locations: None,
            raw_input: None,
            raw_output: None,
            meta: None,
        },
        meta: None,
        options: vec![
            PermissionOption {
                option_id: "a".to_owned(),
                name: "Allow".to_owned(),
                kind: "allow_once".to_owned(),
                meta: None,
            },
            PermissionOption {
                option_id: "r".to_owned(),
                name: "Reject".to_owned(),
                kind: "reject_once".to_owned(),
                meta: None,
            },
        ],
    };
    assert_eq!(params.allow_option().expect("allow").option_id, "a");
    assert_eq!(
        params.reject_outcome(),
        RequestPermissionOutcome::Selected {
            option_id: "r".to_owned()
        }
    );

    let always_first = RequestPermissionParams {
        options: vec![
            PermissionOption {
                option_id: "always".to_owned(),
                name: "Allow always".to_owned(),
                kind: "allow_always".to_owned(),
                meta: None,
            },
            PermissionOption {
                option_id: "once".to_owned(),
                name: "Allow once".to_owned(),
                kind: "allow_once".to_owned(),
                meta: None,
            },
        ],
        ..params.clone()
    };
    assert_eq!(
        always_first.allow_option().expect("allow_once").option_id,
        "once"
    );

    let always_only = RequestPermissionParams {
        options: vec![PermissionOption {
            option_id: "always".to_owned(),
            name: "Allow always".to_owned(),
            kind: "allow_always".to_owned(),
            meta: None,
        }],
        ..params.clone()
    };
    assert_eq!(
        always_only.allow_option().expect("allow_always").option_id,
        "always"
    );

    let unknown_only = RequestPermissionParams {
        options: vec![PermissionOption {
            option_id: "x".to_owned(),
            name: "Future".to_owned(),
            kind: "future_kind".to_owned(),
            meta: None,
        }],
        ..params
    };
    assert!(unknown_only.allow_option().is_none());
    assert_eq!(
        unknown_only.reject_outcome(),
        RequestPermissionOutcome::Cancelled
    );
}

#[test]
fn decoder_handles_crlf_and_recovers_after_oversize() {
    let mut decoder = NewlineDecoder::new();
    let (frames, error) = decoder.feed(b"{\"a\":1}\r\n{\"b\"");
    assert_eq!(frames, vec![b"{\"a\":1}".to_vec()]);
    assert!(error.is_none());
    let (frames, _) = decoder.feed(b":2}\n");
    assert_eq!(frames, vec![b"{\"b\":2}".to_vec()]);

    let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
    let (frames, error) = decoder.feed(&oversized);
    assert!(frames.is_empty());
    assert!(error.is_some());
    let (frames, error) = decoder.feed(b"discarded\n{\"ok\":true}\n");
    assert!(error.is_none());
    assert_eq!(frames, vec![b"{\"ok\":true}".to_vec()]);
}

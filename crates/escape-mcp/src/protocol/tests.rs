use super::*;

#[test]
fn parses_all_message_shapes() {
    let request = Message::parse(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).expect("request");
    assert!(matches!(request, Message::Request(_)));
    let notification = Message::parse(r#"{"jsonrpc":"2.0","method":"x"}"#).expect("notification");
    assert!(matches!(notification, Message::Notification(_)));
    let response = Message::parse(r#"{"jsonrpc":"2.0","id":"a","result":{}}"#).expect("response");
    assert!(matches!(response, Message::Response(_)));
    let error =
        Message::parse(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"nope"}}"#)
            .expect("error response");
    assert!(matches!(error, Message::Response(_)));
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
        assert!(Message::parse(text).is_err(), "accepted {text:?}");
    }
}

#[test]
fn decodes_multiple_newline_frames_and_crlf() {
    let mut decoder = NewlineDecoder::new();
    let (frames, error) = decoder.feed(b"{\"a\":1}\r\n{\"b\"");
    assert_eq!(frames, vec![b"{\"a\":1}".to_vec()]);
    assert!(error.is_none());
    let (frames, _) = decoder.feed(b":2}\n");
    assert_eq!(frames, vec![b"{\"b\":2}".to_vec()]);
}

#[test]
fn caps_frame_and_recovers_on_newline() {
    let mut decoder = NewlineDecoder::new();
    let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
    let (frames, error) = decoder.feed(&oversized);
    assert!(frames.is_empty());
    assert!(matches!(error, Some(McpError::FrameTooLarge)));
    let (frames, error) = decoder.feed(b"discarded\n{\"ok\":true}\r\n");
    assert!(error.is_none());
    assert_eq!(frames, vec![b"{\"ok\":true}".to_vec()]);
}

#[test]
fn decodes_sse_events_with_ids_and_comments() {
    let mut decoder = SseDecoder::new();
    let events = decoder.feed(b": keepalive\r\nevent: message\r\nid: 4\r\ndata: {\"a\":1}\r\n\r\n");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id.as_deref(), Some("4"));
    assert_eq!(events[0].event.as_deref(), Some("message"));
    assert_eq!(events[0].data, r#"{"a":1}"#);
}

#[test]
fn decodes_multiline_sse_data() {
    let mut decoder = SseDecoder::new();
    let mut events = Vec::new();
    events.extend(decoder.feed(b"data: line1\n"));
    events.extend(decoder.feed(b"data: line2\n\n"));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "line1\nline2");
}

#[test]
fn newline_decoder_ignores_blank_lines_and_recovers_after_oversize() {
    let mut decoder = NewlineDecoder::new();
    let (frames, error) = decoder.feed(b"\n\r\n{\"a\":1}\r\n");
    assert!(error.is_none());
    assert_eq!(frames, vec![b"{\"a\":1}".to_vec()]);

    let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
    let (frames, error) = decoder.feed(&oversized);
    assert!(frames.is_empty());
    assert!(matches!(error, Some(McpError::FrameTooLarge)));

    let (frames, error) = decoder.feed(b"discarded\n{\"ok\":true}\r\n");
    assert!(error.is_none());
    assert_eq!(frames, vec![b"{\"ok\":true}".to_vec()]);
}

#[test]
fn sse_decoder_joins_data_split_across_crlf_chunks() {
    let mut decoder = SseDecoder::new();
    let mut events = Vec::new();
    for chunk in [b"data: a\r".as_slice(), b"\ndata: b\r", b"\n\r", b"\n"] {
        events.extend(decoder.feed(chunk));
    }
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "a\nb");
}

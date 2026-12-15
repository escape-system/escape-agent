use super::*;

#[test]
fn encodes_and_decodes_round_trip() {
    let message = serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "x", "params": {}});
    let frame = encode_message(&message).unwrap();
    let mut reader = SyncFrameReader::new(std::io::Cursor::new(frame));
    let decoded = reader.read_message().unwrap().unwrap();
    match decoded {
        RpcMessage::Request { id, method, .. } => {
            assert_eq!(id, RequestId::Number(7));
            assert_eq!(method, "x");
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn accepts_extra_headers_and_case_insensitive_names() {
    let payload = br#"{"jsonrpc":"2.0","method":"n"}"#;
    let frame = format!(
        "content-type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\nX-Other: 1\r\n\r\n",
        payload.len()
    );
    let mut bytes = frame.into_bytes();
    bytes.extend_from_slice(payload);
    let mut reader = SyncFrameReader::new(std::io::Cursor::new(bytes));
    assert!(matches!(
        reader.read_message().unwrap().unwrap(),
        RpcMessage::Notification { .. }
    ));
}

#[test]
fn malformed_headers_error_without_panicking() {
    let cases: &[&[u8]] = &[
        b"Content-Length: x\r\n\r\n{}",
        b"Content-Length: 1\r\nContent-Length: 1\r\n\r\n{",
        b"Nonsense\r\n\r\n{}",
        b"Content-Length: 999999999999999999999\r\n\r\n{}",
        b"\xb0\xad\r\n\r\n",
    ];
    for case in cases {
        let mut reader = SyncFrameReader::new(std::io::Cursor::new(*case));
        assert!(reader.read_frame().is_err(), "case {case:?}");
    }
}

#[test]
fn missing_content_length_is_an_error() {
    let mut reader =
        SyncFrameReader::new(std::io::Cursor::new(b"Content-Type: x\r\n\r\n{}".to_vec()));
    assert!(matches!(
        reader.read_frame(),
        Err(RpcError::MissingContentLength)
    ));
}

#[test]
fn truncated_header_and_body_are_errors() {
    let mut reader = SyncFrameReader::new(std::io::Cursor::new(b"Content-Length: 10\r\n".to_vec()));
    assert!(matches!(
        reader.read_frame(),
        Err(RpcError::MalformedHeader(_))
    ));
    let mut reader = SyncFrameReader::new(std::io::Cursor::new(
        b"Content-Length: 10\r\n\r\n{}".to_vec(),
    ));
    assert!(reader.read_frame().is_err());
}

#[test]
fn parses_responses_with_errors_and_null_ids() {
    let value = serde_json::json!({"jsonrpc":"2.0","id":null,"error":{"code":-1,"message":"bad"}});
    match parse_message(value).unwrap() {
        RpcMessage::Response {
            id: None,
            error: Some(error),
            ..
        } => {
            assert_eq!(error.code, -1);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn rejects_non_jsonrpc_values() {
    for value in [
        serde_json::json!({}),
        serde_json::json!([]),
        serde_json::json!({"id": 1}),
    ] {
        assert!(parse_message(value).is_err());
    }
}

#[test]
fn reader_decodes_multiple_frames_and_rejects_oversized_bodies() {
    let mut bytes = b"Content-Length: 2\n\n{}".to_vec();
    bytes.extend_from_slice(&encode_frame(b"[]"));
    let mut reader = SyncFrameReader::new(std::io::Cursor::new(bytes));
    assert_eq!(reader.read_frame().unwrap(), Some(b"{}".to_vec()));
    assert_eq!(reader.read_frame().unwrap(), Some(b"[]".to_vec()));
    assert_eq!(reader.read_frame().unwrap(), None);

    let header = format!("Content-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1);
    let mut reader = SyncFrameReader::new(std::io::Cursor::new(header.into_bytes()));
    match reader.read_frame() {
        Err(RpcError::BodyTooLarge(length)) => {
            assert_eq!(length, 67_108_865);
            assert_eq!(length, MAX_BODY_BYTES + 1);
        }
        other => panic!("unexpected {other:?}"),
    }
}


#[tokio::test]
async fn prompt_rejects_malformed_empty_svg_and_already_shaped_invalid_media() {
    use base64::Engine as _;

    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);
    let svg_b64 = base64::engine::general_purpose::STANDARD
        .encode(b"<svg xmlns='http://www.w3.org/2000/svg'/>");

    let cases = [
        ("missing ;base64,", json!({ "uri": "data:image/png,abc" })),
        ("empty data url", json!({ "uri": "data:image/png;base64," })),
        (
            "whitespace-only data url",
            json!({ "uri": "data:image/png;base64,  \r\n" }),
        ),
        (
            "already-shaped invalid base64",
            json!({ "data": "not!valid@base64", "mime": "image/png", "source": { "type": "inline" } }),
        ),
        (
            "already-shaped svg mime",
            json!({ "data": svg_b64, "mime": "image/svg+xml", "source": { "type": "inline" } }),
        ),
        (
            "already-shaped svg disguised as png",
            json!({ "data": svg_b64, "mime": "image/png", "source": { "type": "inline" } }),
        ),
        (
            "already-shaped malformed data url in source.uri",
            json!({ "data": "", "mime": "image/png", "source": { "type": "uri", "uri": "data:image/png,abc" } }),
        ),
    ];

    for (label, file) in cases {
        let (status, body) = call(
            &app,
            Method::POST,
            &format!("/api/session/{sid}/prompt"),
            Some(json!({
                "text": "reject me",
                "files": [file]
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body:?}");
        assert_eq!(body.unwrap()["_tag"], "InvalidRequestError", "{label}");
    }

    // Genuinely empty external URI reference stays accepted verbatim.
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({
            "id": "msg_ext_uri_ok",
            "text": "read this ref",
            "delivery": "steer",
            "files": [{
                "data": "",
                "mime": "text/plain",
                "source": { "type": "uri", "uri": "file:///tmp/a.txt" }
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (_, messages) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/message"),
        None,
    )
    .await;
    let msg = messages
        .unwrap()
        .get("data")
        .and_then(|d| d.as_array())
        .unwrap()
        .iter()
        .find(|m| m["id"] == "msg_ext_uri_ok")
        .cloned()
        .expect("message found");
    assert_eq!(msg["files"][0]["data"], "");
    assert_eq!(
        msg["files"][0]["source"],
        json!({ "type": "uri", "uri": "file:///tmp/a.txt" })
    );
}

#[tokio::test]
async fn prompt_rejects_oversized_inline_media_over_10_mib() {
    use base64::Engine as _;

    let harness = harness().await;
    let app = router(harness.state.clone());
    let sid = session_id(&create_session(&app, json!({})).await);

    let mut raw = b"\x89PNG\r\n\x1a\n".to_vec();
    raw.resize(10 * 1024 * 1024 + 1, b'A');
    let encoded = base64::engine::general_purpose::STANDARD.encode(&raw);

    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({
            "text": "too big",
            "files": [{
                "uri": format!("data:image/png;base64,{encoded}"),
                "name": "huge.png"
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "PayloadTooLargeError");
}

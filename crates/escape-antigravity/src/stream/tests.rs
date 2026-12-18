use super::dedup::compute_dedup_delta;
use super::*;

#[test]
fn decodes_wrapped_thinking_text_tool_and_caches_signature() {
    let sig_cache = Arc::new(Mutex::new(
        SignatureCache::load(None, crate::config::SignatureCacheConfig::default(), 1000)
            .expect("cache"),
    ));
    let mut decoder = CloudCodeSseDecoder::new(
        ModelFamily::Gemini,
        "ses_x".to_owned(),
        Some(sig_cache.clone()),
        1000,
    );

    let sse = concat!(
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"Thinking...\",\"thoughtSignature\":\"sig_1234567890abcdef\"}]}}]}}\n\n",
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}]}}]}}\n\n",
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a.txt\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2,\"thoughtsTokenCount\":1,\"totalTokenCount\":6}}}\n\n",
        "data: [DONE]\n\n"
    );

    let mut events = decoder.push_bytes(sse.as_bytes()).expect("push");
    events.extend(decoder.finish().expect("finish"));

    assert!(events.contains(&LlmEvent::ReasoningDelta {
        delta: "Thinking...".to_owned()
    }));
    assert!(events.contains(&LlmEvent::TextDelta {
        delta: "Hello".to_owned()
    }));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LlmEvent::ToolCall { name, .. } if name == "read"))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, LlmEvent::Finish { reason, .. } if reason == "tool-calls"))
    );

    let cached = sig_cache
        .lock()
        .expect("lock")
        .get("ses_x", "Thinking...", 1500)
        .expect("sig cached");
    assert_eq!(cached.signature, "sig_1234567890abcdef");
}

#[test]
fn empty_stream_returns_empty_stream_failure() {
    let mut decoder = CloudCodeSseDecoder::new(ModelFamily::Gemini, "s".to_owned(), None, 1000);
    decoder
        .push_bytes(b"data: {\"response\":{\"candidates\":[]}}\n\ndata: [DONE]\n\n")
        .expect("push");
    assert_eq!(decoder.finish(), Err(StreamDecodeFailure::EmptyStream));
}

#[test]
fn dedup_delta_emits_only_suffix_for_normal_prefix_extension() {
    assert_eq!(
        compute_dedup_delta("The quick brown fox", "The quick brown fox jumps over"),
        " jumps over"
    );
    assert_eq!(compute_dedup_delta("same", "same"), "");
    assert_eq!(compute_dedup_delta("", "first"), "first");
}

#[test]
fn dedup_delta_merges_non_prefix_overlap_without_repeated_text() {
    let accumulated = "alpha beta gamma delta epsilon";
    let incoming = "beta gamma delta epsilon zeta";
    assert_eq!(compute_dedup_delta(accumulated, incoming), " zeta");

    let mut full = accumulated.to_owned();
    full.push_str(compute_dedup_delta(accumulated, incoming));
    assert_eq!(full, "alpha beta gamma delta epsilon zeta");
    assert_eq!(full.matches("beta gamma delta epsilon").count(), 1);
}

#[test]
fn dedup_delta_does_not_duplicate_reordered_cumulative_frame() {
    let prefix = "第一段前言，这里是累积的中文文本，用于测试重叠边界";
    let accumulated = format!("{prefix}，后续新增内容");
    let incoming = format!("{prefix}，后续新增内容，再追加一段");
    let delta = compute_dedup_delta(&accumulated, &incoming);
    assert_eq!(delta, "，再追加一段");

    let mut full = accumulated.clone();
    full.push_str(delta);
    assert_eq!(full, incoming);
    assert_eq!(
        full.matches("这里是累积的中文文本，用于测试重叠边界")
            .count(),
        1
    );
}

#[test]
fn dedup_delta_emits_whole_incoming_for_no_overlap_segment() {
    assert_eq!(
        compute_dedup_delta("alpha beta gamma", "completely separate segment"),
        "completely separate segment"
    );
    assert_eq!(compute_dedup_delta("alpha beta gamma", "short"), "short");
}

#[test]
fn snapshot_normal_prefix_extension_emits_only_suffix() {
    let accumulated = "The quick brown fox jumps";
    let incoming = "The quick brown fox jumps over the lazy dog";
    assert_eq!(
        compute_dedup_delta(accumulated, incoming),
        " over the lazy dog"
    );
}

#[test]
fn snapshot_reordered_cumulative_frame_does_not_duplicate_text() {
    let accumulated = "alpha beta gamma delta epsilon zeta";
    let incoming = "alpha beta gamma epsilon zeta";
    let delta = compute_dedup_delta(accumulated, incoming);
    assert_eq!(delta, "");
    assert_eq!(accumulated.matches("alpha beta gamma").count(), 1);
}

#[test]
fn snapshot_revised_frame_does_not_reemit_full_text() {
    let accumulated = "The answer is 42 and here is more explanatory context text";
    let incoming = "The answer is 57 and here is more explanatory context text";
    assert_eq!(compute_dedup_delta(accumulated, incoming), "");
    assert_eq!(accumulated.matches("The answer is").count(), 1);
}

#[test]
fn snapshot_genuinely_new_segment_is_emitted_once() {
    let accumulated = "The answer is 42 and here is more explanatory context text";
    let incoming = "Separate follow-up: please open config.rs and inspect line 42 now";
    let delta = compute_dedup_delta(accumulated, incoming);
    assert_eq!(delta, incoming);
    assert_eq!(
        format!("{accumulated}{delta}")
            .matches("Separate follow-up:")
            .count(),
        1
    );
}

#[test]
fn tool_calls_with_distinct_provider_ids_are_preserved() {
    let mut decoder = CloudCodeSseDecoder::new(ModelFamily::Gemini, "s".to_owned(), None, 1000);
    let sse = concat!(
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"call_alpha\",\"name\":\"read\",\"args\":{}}}]}}]}}\n\n",
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"call_beta\",\"name\":\"read\",\"args\":{}}}]}}]}}\n\n"
    );
    let events = decoder.push_bytes(sse.as_bytes()).expect("push");
    let ids: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            LlmEvent::ToolCall { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, vec!["call_alpha", "call_beta"]);
}

#[test]
fn tool_calls_without_ids_stay_distinct() {
    let mut decoder = CloudCodeSseDecoder::new(ModelFamily::Gemini, "s".to_owned(), None, 1000);
    let sse = concat!(
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{}}}]}}]}}\n\n",
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"\",\"name\":\"read\",\"args\":{}}}]}}]}}\n\n"
    );
    let events = decoder.push_bytes(sse.as_bytes()).expect("push");
    let ids: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            LlmEvent::ToolCall { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert!(!ids[0].starts_with("tool_") && !ids[1].starts_with("tool_"));
}

#[test]
fn thought_signature_mention_is_not_an_order_error() {
    assert!(!is_thinking_order_error(
        "quota exhausted: thought signature telemetry unavailable"
    ));
    assert!(!is_thinking_order_error(
        "invalid request: unsupported temperature value"
    ));
    assert!(is_thinking_order_error(
        "invalid request: functionCall is missing a thought_signature"
    ));
    assert!(is_thinking_order_error(
        "thinking_block_order: thought signature blocks must be ordered before text"
    ));
    assert!(is_thinking_order_error(
        "invalid signature in thinking block"
    ));
    assert!(is_thinking_order_error(
        "corrupted thought_signature in history"
    ));
}

#[test]
fn snapshot_incremental_delta_is_not_dropped_by_subsequence_match() {
    let accumulated = "Please inspect src/main.rs, crates/escape-llm/src/client.rs, and tests/http.rs for streaming timeout details and error handling paths.";
    let incoming = ", and retry stream read.";
    assert_eq!(compute_dedup_delta(accumulated, incoming), incoming);
}

#[test]
fn tool_call_emits_input_lifecycle_and_caches_real_signature() {
    let sig_cache = Arc::new(Mutex::new(
        SignatureCache::load(None, crate::config::SignatureCacheConfig::default(), 1000)
            .expect("cache"),
    ));
    let mut decoder = CloudCodeSseDecoder::new(
        ModelFamily::Gemini,
        "ses_tool_sig".to_owned(),
        Some(sig_cache.clone()),
        1000,
    );
    let sse = concat!(
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"id\":\"call_1\",\"name\":\"subagent\",\"args\":{\"agent\":\"explore\"}},\"thoughtSignature\":\"sig_real_function_call_token\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut events = decoder.push_bytes(sse.as_bytes()).expect("push");
    events.extend(decoder.finish().expect("finish"));

    let start_pos = events
        .iter()
        .position(|e| matches!(e, LlmEvent::ToolInputStart { id, name } if id == "call_1" && name == "subagent"))
        .expect("ToolInputStart emitted");
    let end_pos = events
        .iter()
        .position(|e| matches!(e, LlmEvent::ToolInputEnd { id, .. } if id == "call_1"))
        .expect("ToolInputEnd emitted");
    let call_pos = events
        .iter()
        .position(|e| matches!(e, LlmEvent::ToolCall { id, name, .. } if id == "call_1" && name == "subagent"))
        .expect("ToolCall emitted");
    assert!(start_pos < end_pos && end_pos < call_pos);

    let mut guard = sig_cache.lock().expect("lock");
    let mut contents = vec![serde_json::json!({
        "role": "model",
        "parts": [{
            "functionCall": {
                "id": "call_1",
                "name": "subagent",
                "args": { "agent": "explore" }
            }
        }]
    })];
    crate::thinking::repair_contents_thinking(
        &mut contents,
        ModelFamily::Gemini,
        true,
        true,
        "ses_tool_sig",
        Some(&mut guard),
        1200,
    );
    assert_eq!(
        contents[0]["parts"][0]["thoughtSignature"],
        "sig_real_function_call_token"
    );
}

#[test]
fn decodes_split_utf8_chunks_and_mixed_crlf_lf_frames() {
    let mut decoder =
        CloudCodeSseDecoder::new(ModelFamily::Gemini, "ses_utf8".to_owned(), None, 1000);
    let frame1 = "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Merhaba düny\u{00e4} 🌍\"}]}}]}}\r\n\r\n";
    let frame2 = "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Merhaba düny\u{00e4} 🌍!\"}]},\"finishReason\":\"STOP\"}]}}\n\n";
    let combined = format!("{frame1}{frame2}data: [DONE]\n\n");
    let bytes = combined.as_bytes();
    // Split right inside the 4-byte emoji sequence (bytes near "🌍").
    let split_at = frame1.find("🌍").expect("emoji") + 2;
    let mut events = decoder.push_bytes(&bytes[..split_at]).expect("part 1");
    events.extend(decoder.push_bytes(&bytes[split_at..]).expect("part 2"));
    events.extend(decoder.finish().expect("finish"));

    let text: String = events
        .iter()
        .filter_map(|e| match e {
            LlmEvent::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Merhaba düny\u{00e4} 🌍!");
    assert!(!text.contains('\u{FFFD}'));
}

#[test]
fn prompt_block_reason_and_nested_response_error_surface_cleanly() {
    let mut blocked =
        CloudCodeSseDecoder::new(ModelFamily::Gemini, "ses_blk".to_owned(), None, 1000);
    blocked
        .push_bytes(b"data: {\"response\":{\"promptFeedback\":{\"blockReason\":\"PROHIBITED_CONTENT\",\"blockReasonMessage\":\"policy\"}}}\n\n")
        .expect("push");
    assert_eq!(
        blocked.finish(),
        Err(StreamDecodeFailure::Fatal(
            "Cloud Code blocked prompt (PROHIBITED_CONTENT: policy)".to_owned()
        ))
    );

    let mut nested =
        CloudCodeSseDecoder::new(ModelFamily::Gemini, "ses_nest".to_owned(), None, 1000);
    let err = nested
        .push_bytes(
            b"data: {\"response\":{\"error\":{\"message\":\"RESOURCE_EXHAUSTED: Quota exceeded for quota metric\"}}}\n\n",
        )
        .expect_err("nested error should fail");
    assert!(matches!(err, StreamDecodeFailure::QuotaExhausted(_)));
}

#[test]
fn dedup_preserves_repeated_incremental_lines_and_similar_sentences() {
    let acc_code = "fn example() {\n    return Ok(());\n";
    let dup_line = "    return Ok(());\n";
    assert_eq!(compute_dedup_delta(acc_code, dup_line), dup_line);

    let s1 = "The value of x is 1 in this test case.";
    let s2 = "The value of y is 2 in this test case.";
    assert_eq!(compute_dedup_delta(s1, s2), s2);
}

#[test]
fn decoder_caches_multi_thought_signatures_separately_and_coerces_enum_args() {
    let sig_cache = Arc::new(Mutex::new(
        SignatureCache::load(None, crate::config::SignatureCacheConfig::default(), 1000)
            .expect("cache"),
    ));
    let tool = escape_llm::ToolDef::new(
        "set_port",
        "Set port",
        serde_json::json!({
            "type": "object",
            "properties": {
                "port": { "type": "integer", "enum": [80, 443, 8080] }
            }
        }),
    );
    let mut decoder = CloudCodeSseDecoder::new(
        ModelFamily::Claude,
        "ses_multi".to_owned(),
        Some(sig_cache.clone()),
        1000,
    )
    .with_tool_schemas(&[tool]);

    let sse = concat!(
        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[",
        "{\"thought\":true,\"text\":\"First independent thought block\",\"thoughtSignature\":\"sig_first_thought_0123456789\"},",
        "{\"thought\":true,\"text\":\"Second independent thought block\",\"thoughtSignature\":\"sig_second_thought_012345678\"},",
        "{\"functionCall\":{\"id\":\"call_port\",\"name\":\"set_port\",\"args\":{\"port\":\"8080\"}}}",
        "]},\"finishReason\":\"STOP\"}]}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut events = decoder.push_bytes(sse.as_bytes()).expect("push");
    events.extend(decoder.finish().expect("finish"));

    let mut guard = sig_cache.lock().expect("lock");
    assert_eq!(
        guard
            .get("ses_multi", "First independent thought block", 1100)
            .map(|h| h.signature),
        Some("sig_first_thought_0123456789".to_owned())
    );
    assert_eq!(
        guard
            .get("ses_multi", "Second independent thought block", 1100)
            .map(|h| h.signature),
        Some("sig_second_thought_012345678".to_owned())
    );

    let tool_input = events.iter().find_map(|e| match e {
        LlmEvent::ToolCall { name, input, .. } if name == "set_port" => Some(input.clone()),
        _ => None,
    });
    assert_eq!(tool_input, Some(serde_json::json!({ "port": 8080 })));
}

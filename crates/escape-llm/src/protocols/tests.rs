
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_input_repairs_unquoted_expectation() {
        let mut events = Vec::new();
        let raw = r#"{"command": "git rev-parse HEAD", "expectation": why=Read git HEAD/origin/status; expect matching SHAs and clean tree, "expect_seconds": 15, "intervene_after_seconds": 30}"#;
        let value = parse_tool_input(raw, &mut events);
        assert!(events.is_empty());
        assert_eq!(value["command"], "git rev-parse HEAD");
        assert_eq!(
            value["expectation"],
            "why=Read git HEAD/origin/status; expect matching SHAs and clean tree"
        );
        assert_eq!(value["expect_seconds"], 15);
    }

    #[test]
    fn parse_tool_input_preserves_malformed_json_without_provider_error() {
        let mut events = Vec::new();
        let raw = r#"{"command": "git status""#;
        let value = parse_tool_input(raw, &mut events);
        assert!(
            events.is_empty(),
            "malformed tool input must not emit ProviderError"
        );
        assert_eq!(value, Value::String(raw.to_string()));
    }

    #[test]
    fn anthropic_closed_tool_block_sets_tool_calls_finish_reason() {
        let mut decoder = anthropic::Decoder::default();
        let events_in = [
            SseEvent {
                event: Some("content_block_start".to_string()),
                data: r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read","input":{}}}"#.to_string(),
            },
            SseEvent {
                event: Some("content_block_delta".to_string()),
                data: r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.txt\"}"}}"#.to_string(),
            },
            SseEvent {
                event: Some("content_block_stop".to_string()),
                data: r#"{"type":"content_block_stop","index":0}"#.to_string(),
            },
            SseEvent {
                event: Some("message_delta".to_string()),
                data: r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#.to_string(),
            },
            SseEvent {
                event: Some("message_stop".to_string()),
                data: r#"{"type":"message_stop"}"#.to_string(),
            },
        ];
        let mut emitted = Vec::new();
        for ev in &events_in {
            emitted.extend(decoder.event(ev));
        }
        assert!(decoder.had_completion());
        let finish = emitted
            .iter()
            .find_map(|event| match event {
                LlmEvent::Finish { reason, .. } => Some(reason.as_str()),
                _ => None,
            })
            .expect("finish event");
        assert_eq!(finish, "tool-calls");
    }

    #[test]
    fn openai_closes_completed_tool_call_when_next_index_starts() {
        let mut decoder = openai::Decoder::default();
        let ev0 = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_0","function":{"name":"subagent","arguments":"{\"description\":\"first\","}}]}}]}"#.to_string(),
        });
        assert!(
            ev0.iter()
                .any(|ev| matches!(ev, LlmEvent::ToolInputStart { id, .. } if id == "call_0"))
        );
        assert!(!ev0.iter().any(|ev| matches!(ev, LlmEvent::ToolCall { .. })));

        let ev1 = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"prompt\":\"go\"}"}}]}}]}"#.to_string(),
        });
        assert!(!ev1.iter().any(|ev| matches!(ev, LlmEvent::ToolCall { .. })));

        let ev2 = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_1","function":{"name":"subagent","arguments":"{"}}]}}]}"#.to_string(),
        });
        assert!(ev2
            .iter()
            .any(|ev| matches!(ev, LlmEvent::ToolCall { id, name, .. } if id == "call_0" && name == "subagent")));
        assert!(
            ev2.iter()
                .any(|ev| matches!(ev, LlmEvent::ToolInputStart { id, .. } if id == "call_1"))
        );
    }

    #[test]
    fn openai_closes_tool_calls_on_finish_reason_before_done() {
        let mut decoder = openai::Decoder::default();
        let _ = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"subagent","arguments":"{\"description\":\"d\",\"prompt\":\"p\"}"}}]}}]}"#.to_string(),
        });
        let on_reason = decoder.event(&SseEvent {
            event: None,
            data: r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#.to_string(),
        });
        assert!(
            on_reason
                .iter()
                .any(|ev| matches!(ev, LlmEvent::ToolCall { id, .. } if id == "call_a"))
        );
        let on_done = decoder.event(&SseEvent {
            event: None,
            data: "[DONE]".to_string(),
        });
        assert!(
            on_done
                .iter()
                .any(|ev| matches!(ev, LlmEvent::Finish { reason, .. } if reason == "tool-calls"))
        );
    }

    #[test]
    fn json_error_preserves_error_type_for_classification() {
        let value = serde_json::json!({
            "error": {
                "type": "invalid_request_error",
                "message": "Could not read request body"
            }
        });
        let msg = json_error(&value).expect("error message");
        assert_eq!(msg, "invalid_request_error: Could not read request body");
        assert_eq!(
            crate::error::classify_provider_message(&msg),
            crate::error::FailureKind::InvalidRequest
        );
        assert!(!crate::error::classify_provider_message(&msg).is_retryable());
    }
}

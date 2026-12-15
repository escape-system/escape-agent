use super::*;

#[allow(clippy::needless_pass_by_value)] // fixtures are consumed by serde_json::from_value
fn round_trip<T>(fixture: Value) -> T
where
    T: serde::de::DeserializeOwned + Serialize + PartialEq + std::fmt::Debug,
{
    let parsed: T = serde_json::from_value(fixture.clone()).expect("fixture deserializes");
    let out = serde_json::to_value(&parsed).expect("message serializes");
    assert_eq!(out, fixture, "message must round-trip unchanged");
    assert!(
        !serde_json::to_string(&parsed).unwrap().contains("null"),
        "optional fields must be omitted, not null"
    );
    parsed
}

#[test]
fn user_message_round_trips() {
    let fixture = serde_json::json!({
        "id": "msg_0123456789abABCDEFGHIJKLMN",
        "time": {"created": 1_730_000_000_000_i64},
        "type": "user",
        "text": "read the file",
        "files": [{
            "data": "aGk=",
            "mime": "text/plain",
            "source": {"type": "inline"},
            "name": "a.txt"
        }],
        "agents": [{"name": "build"}],
        "skills": [{"id": "skl_1", "name": "rust", "text": "use rust"}]
    });
    let message: Message = round_trip(fixture);
    assert_eq!(message.kind(), "user");
    assert!(matches!(message.body, MessageBody::User(_)));
}

#[test]
fn assistant_message_with_text_and_tool_parts_round_trips() {
    let fixture = serde_json::json!({
        "id": "msg_0123456789abABCDEFGHIJKLMN",
        "time": {"created": 1, "streamed": 2, "completed": 3},
        "type": "assistant",
        "agent": "build",
        "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
        "content": [
            {"type": "text", "text": "reading"},
            {
                "type": "tool",
                "id": "call_1",
                "name": "read",
                "executed": true,
                "state": {
                    "status": "completed",
                    "input": {"path": "a.txt"},
                    "content": [{"type": "text", "text": "hi"}],
                    "metadata": {"lines": 1}
                },
                "time": {"created": 4, "ran": 5, "completed": 6}
            }
        ],
        "finish": "tool-calls",
        "cost": 0.0007,
        "tokens": {
            "input": 10,
            "output": 5,
            "reasoning": 2,
            "cache": {"read": 3, "write": 1}
        }
    });
    let message: Message = round_trip(fixture);
    assert_eq!(message.kind(), "assistant");
    let MessageBody::Assistant(assistant) = message.body else {
        panic!("expected assistant message");
    };
    assert_eq!(assistant.content.len(), 2);
    assert!(matches!(assistant.content[0], AssistantPart::Text(_)));
    let AssistantPart::Tool(tool) = &assistant.content[1] else {
        panic!("expected tool part");
    };
    assert!(matches!(tool.state, ToolState::Completed { .. }));
}

#[test]
fn every_tool_state_round_trips() {
    let fixtures = [
        serde_json::json!({"status": "streaming", "input": "{\"path\":"}),
        serde_json::json!({
            "status": "running",
            "input": {"path": "a.txt"},
            "metadata": {"progress": 0.5}
        }),
        serde_json::json!({
            "status": "completed",
            "input": {"path": "a.txt"},
            "content": [{"type": "text", "text": "hi"}],
            "metadata": {"lines": 1}
        }),
        serde_json::json!({
            "status": "error",
            "input": {"path": "missing"},
            "error": {"type": "ToolError", "message": "missing file"},
            "content": [{"type": "text", "text": "E_NOENT"}]
        }),
    ];
    for fixture in fixtures {
        let state: ToolState = round_trip(fixture.clone());
        let status = serde_json::to_value(&state).unwrap()["status"].clone();
        assert_eq!(status, fixture["status"]);
    }
}

#[test]
fn completed_tool_state_omits_empty_metadata() {
    let state = ToolState::Completed {
        input: Map::new(),
        content: vec![ToolContent::Text {
            text: "ok".to_owned(),
        }],
        metadata: None,
    };
    let text = serde_json::to_string(&state).unwrap();
    assert!(!text.contains("metadata"));
    assert!(!text.contains("null"));
}

#[test]
fn file_tool_content_round_trips() {
    let fixture = serde_json::json!({"type": "file", "uri": "media:abc", "mime": "image/png"});
    round_trip::<ToolContent>(fixture);
}

#[test]
fn compaction_message_discriminates_on_status() {
    let fixture = serde_json::json!({
        "id": "msg_0123456789abABCDEFGHIJKLMN",
        "time": {"created": 1},
        "type": "compaction",
        "status": "completed",
        "reason": "auto",
        "summary": "collapsed"
    });
    let message: Message = round_trip(fixture);
    assert_eq!(message.kind(), "compaction");
}

#[test]
fn idle_message_round_trips() {
    let fixture = serde_json::json!({
        "id": "msg_0123456789abABCDEFGHIJKLMN",
        "time": {"created": 1},
        "type": "idle",
        "outcome": "interrupted"
    });
    let message: Message = round_trip(fixture);
    assert_eq!(message.kind(), "idle");
}

#[test]
fn location_switched_uses_camel_case_ids() {
    let fixture = serde_json::json!({
        "id": "msg_0123456789abABCDEFGHIJKLMN",
        "time": {"created": 1},
        "type": "location-switched",
        "location": {"directory": "/work"},
        "projectID": "prj_0123456789abABCDEFGHIJKLMN",
        "subpath": "crates",
        "previous": {"location": {"directory": "/old"}}
    });
    round_trip::<Message>(fixture);
}

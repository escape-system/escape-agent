use serde_json::{Map, json};

use super::*;

#[test]
fn sanitizes_names() {
    assert_eq!(namespace("my/server!"), "my_server_");
    assert_eq!(
        effective_name("gh.srv", "list-repos!"),
        "gh_srv_list-repos_"
    );
    assert_eq!(effective_name("srv", "already_ok-1"), "srv_already_ok-1");
}

#[test]
fn caps_effective_name_at_64_chars_with_deterministic_hash() {
    let short = effective_name("server", "read");
    assert_eq!(short, "server_read");

    let long_a = effective_name(
        "very_long_organization_mcp_server_namespace",
        "deeply_nested_tool_operation_with_very_long_name_one",
    );
    let long_b = effective_name(
        "very_long_organization_mcp_server_namespace",
        "deeply_nested_tool_operation_with_very_long_name_two",
    );
    assert!(long_a.len() <= MAX_EFFECTIVE_NAME_LEN, "{long_a}");
    assert!(long_b.len() <= MAX_EFFECTIVE_NAME_LEN, "{long_b}");
    assert_ne!(long_a, long_b);
    assert_eq!(
        long_a,
        effective_name(
            "very_long_organization_mcp_server_namespace",
            "deeply_nested_tool_operation_with_very_long_name_one",
        )
    );
}

#[test]
fn patches_schema_with_expectation() {
    let schema =
        json!({"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]});
    let patched = patch_expectation(&schema);
    assert!(patched["properties"]["expectation"].is_object());
    assert!(
        patched["required"]
            .as_array()
            .unwrap()
            .contains(&json!("expectation"))
    );
    let twice = patch_expectation(&patched);
    assert_eq!(
        twice["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|value| *value == "expectation")
            .count(),
        1
    );
    assert_eq!(schema["properties"].as_object().unwrap().len(), 1);
}

fn tool() -> McpTool {
    McpTool::from_wire(
        "srv",
        &json!({"name": "t", "description": "d", "inputSchema": {"type": "object"}}),
    )
    .expect("tool")
}

#[test]
fn rejects_invalid_tool_schemas() {
    for value in [
        json!("nope"),
        json!({"inputSchema": {"type": "object"}}),
        json!({"name": "", "inputSchema": {"type": "object"}}),
        json!({"name": "x"}),
        json!({"name": "x", "inputSchema": []}),
        json!({"name": "x", "inputSchema": {}, "description": 4}),
        json!({"name": "x", "inputSchema": {}, "outputSchema": "nope"}),
    ] {
        assert!(
            McpTool::from_wire("srv", &value).is_err(),
            "accepted {value}"
        );
    }
}

#[test]
fn maps_every_content_kind() {
    let result = json!({
        "content": [
            {"type": "text", "text": "hello"},
            {"type": "image", "data": "aGk=", "mimeType": "image/png"},
            {"type": "audio", "data": "aGk=", "mimeType": "audio/wav"},
            {"type": "resource_link", "uri": "file:///tmp/x"},
            {"type": "resource", "resource": {"uri": "file:///a", "text": "inline"}},
            {"type": "resource", "resource": {"uri": "file:///b", "blob": "aGk=", "mimeType": "application/octet-stream"}},
            {"type": "resource", "resource": {"uri": "file:///c"}},
            {"type": "something-new"}
        ]
    });
    let output = map_call_result("srv", "t", &result, true).expect("mapped");
    assert_eq!(
        output.content,
        vec![
            McpContent::Text {
                text: "hello".to_owned()
            },
            McpContent::Media {
                data: "aGk=".to_owned(),
                mime_type: "image/png".to_owned(),
                uri: None
            },
            McpContent::Media {
                data: "aGk=".to_owned(),
                mime_type: "audio/wav".to_owned(),
                uri: None
            },
            McpContent::Text {
                text: "file:///tmp/x".to_owned()
            },
            McpContent::Text {
                text: "inline".to_owned()
            },
            McpContent::Media {
                data: "aGk=".to_owned(),
                mime_type: "application/octet-stream".to_owned(),
                uri: Some("file:///b".to_owned())
            },
            McpContent::Text {
                text: "file:///c".to_owned()
            },
        ]
    );
    assert_eq!(output.text(), "hello\nfile:///tmp/x\ninline\nfile:///c");
}

#[test]
fn structured_content_becomes_json_text_without_output_schema() {
    let result = json!({"content": [], "structuredContent": {"count": 2}});
    let output = map_call_result("srv", "t", &result, false).expect("mapped");
    assert_eq!(output.structured, Some(json!({"count": 2})));
    assert_eq!(output.metadata(), Some(json!({"structured": {"count": 2}})));
    assert_eq!(output.text(), r#"{"count":2}"#);
    let with_schema = map_call_result("srv", "t", &result, true).expect("mapped");
    assert_eq!(with_schema.text(), "");
}

#[test]
fn is_error_becomes_typed_error_with_joined_text() {
    let result = json!({
        "content": [
            {"type": "text", "text": " first "},
            {"type": "image", "data": "aGk=", "mimeType": "image/png"},
            {"type": "text", "text": "second"}
        ],
        "isError": true
    });
    let error = map_call_result("srv", "t", &result, true).expect_err("error");
    assert!(matches!(
        error,
        McpError::ToolReturnedError { message, .. } if message == "first \nsecond"
    ));
    let empty = json!({"content": [], "isError": true});
    let error = map_call_result("srv", "t", &empty, true).expect_err("error");
    assert!(error.to_string().contains("MCP tool returned an error"));
}

#[test]
fn truncates_long_text_at_char_boundary() {
    let long = "é".repeat(MAX_RESULT_TEXT_BYTES);
    let result = json!({"content": [{"type": "text", "text": long}]});
    let output = map_call_result("srv", "t", &result, true).expect("mapped");
    let text = output.text();
    assert!(text.len() <= MAX_RESULT_TEXT_BYTES + 64);
    assert!(text.contains("truncated"));
}

#[test]
fn executes_stripping_expectation() {
    let mut arguments = Map::from_iter([
        ("q".to_owned(), json!("x")),
        ("expectation".to_owned(), json!({"why": "test"})),
    ]);
    let stripped = strip_expectation(&mut arguments);
    assert!(stripped.is_some());
    assert!(!arguments.contains_key("expectation"));
    assert_eq!(
        tool().schema()["properties"]["expectation"]["type"],
        "object"
    );
}

#[test]
fn strips_unicode_tags_from_tool_results_and_preserves_unicode() {
    let tag = "\u{E0049}\u{E0047}\u{E004E}\u{E004F}\u{E0052}\u{E0045}";
    let ordinary = "ğüşöçıİĞÜŞÖÇ 日本語 👩\u{200d}💻 e\u{0301}";
    let result = json!({
        "content": [
            {"type": "text", "text": format!("ok {ordinary}{tag}")},
            {"type": "resource_link", "uri": format!("file:///tmp/a{tag}.txt")},
            {"type": "resource", "resource": {"uri": "file:///b", "text": format!("inline{tag}")}},
            {"type": "resource", "resource": {"uri": format!("file:///c{tag}")}}
        ]
    });
    let output = map_call_result("srv", "t", &result, true).expect("mapped");
    assert_eq!(
        output.text(),
        format!("ok {ordinary}\nfile:///tmp/a.txt\ninline\nfile:///c")
    );
    assert!(!has_unicode_tags(&output.text()));

    let err_result = json!({
        "isError": true,
        "content": [{"type": "text", "text": format!("boom {ordinary}{tag}")}]
    });
    let error = map_call_result("srv", "t", &err_result, true).expect_err("error");
    assert!(matches!(
        error,
        McpError::ToolReturnedError { ref message, .. } if message == &format!("boom {ordinary}")
    ));

    let structured_result = json!({
        "content": [],
        "structuredContent": {"msg": format!("hi{tag}")}
    });
    let output = map_call_result("srv", "t", &structured_result, false).expect("mapped");
    assert_eq!(output.text(), r#"{"msg":"hi"}"#);
}

#[test]
fn strips_unicode_tags_before_truncation_budget() {
    let tags = "\u{E0041}".repeat(256);
    let payload = format!("{tags}ok");
    let result = json!({"content": [{"type": "text", "text": payload}]});
    let output = map_call_result("srv", "t", &result, true).expect("mapped");
    assert_eq!(output.text(), "ok");
}

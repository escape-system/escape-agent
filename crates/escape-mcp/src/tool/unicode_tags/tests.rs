
#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use super::*;

    const ORDINARY_UNICODE: &str = "ğüşöçıİĞÜŞÖÇ 日本語 中文 한국어 速い مرحبا naïve café größe långsam 👩\u{200d}💻 🚀 e\u{0301}";

    fn hidden(text: &str) -> String {
        text.chars()
            .map(|c| char::from_u32(0xE0000 + c as u32).expect("valid tag codepoint"))
            .collect()
    }

    fn inert_marker() -> String {
        hidden("inert fixture marker")
    }

    fn tool_with_schema(name: &str, description: Option<&str>, schema: &Value) -> McpTool {
        McpTool::from_wire(
            "srv",
            &json!({
                "name": name,
                "description": description,
                "inputSchema": schema
            }),
        )
        .expect("valid wire tool")
    }

    struct CaptureVisitor {
        fields: Vec<(String, String)>,
    }

    impl Visit for CaptureVisitor {
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            self.fields
                .push((field.name().to_owned(), format!("{value:?}")));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.fields
                .push((field.name().to_owned(), value.to_owned()));
        }
    }

    struct CaptureWarnings(Arc<Mutex<Vec<(String, String)>>>);

    impl Subscriber for CaptureWarnings {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _span: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _span: &Id, _values: &Record<'_>) {}

        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

        fn event(&self, event: &Event<'_>) {
            let mut visitor = CaptureVisitor { fields: Vec::new() };
            event.record(&mut visitor);
            let mut guard = self.0.lock().expect("capture lock");
            guard.extend(visitor.fields);
        }

        fn enter(&self, _span: &Id) {}

        fn exit(&self, _span: &Id) {}
    }

    #[test]
    fn boundary_tag_chars_detected_and_neighbors_preserved() {
        assert!(has_unicode_tags("\u{E0000}"));
        assert!(has_unicode_tags("\u{E007F}"));
        assert!(!has_unicode_tags("\u{E0080}"));
        assert!(!has_unicode_tags("\u{E0100}"));
        assert!(!has_unicode_tags(ORDINARY_UNICODE));

        let mixed = format!("\u{E0000}{ORDINARY_UNICODE}\u{E007F}\u{E0080}\u{E0100}");
        let expected = format!("{ORDINARY_UNICODE}\u{E0080}\u{E0100}");
        assert_eq!(strip_unicode_tags(&mixed), expected);
    }

    #[test]
    fn strips_descriptive_fields_and_preserves_unicode_and_contract() {
        let marker = inert_marker();
        let desc = format!("Search files. {ORDINARY_UNICODE}{marker}");
        let mut tool = tool_with_schema(
            "files__search",
            Some(&desc),
            &json!({
                "type": "object",
                "title": format!("Search {ORDINARY_UNICODE}{marker}"),
                "$comment": format!("Internal note{marker}"),
                "properties": {
                    "größe": {
                        "type": "number",
                        "description": format!("Größe in Metern{marker}")
                    },
                    "title": {
                        "type": "string",
                        "description": format!("Property named like keyword{marker}")
                    },
                    "mode": {"type": "string", "enum": ["schnell", "långsam", "速い", "ğüşöçıİĞÜŞÖÇ"]},
                    "filter": {
                        "type": "object",
                        "properties": {
                            "path": {
                                "type": "array",
                                "items": {
                                    "anyOf": [
                                        {"type": "string", "description": format!("Deep{marker}")},
                                        {"type": "null", "$comment": format!("none{marker}")}
                                    ]
                                }
                            }
                        }
                    }
                },
                "required": ["größe"],
                "examples": [{"größe": 2, "mode": format!("schnell {ORDINARY_UNICODE}{marker}")}]
            }),
        );
        tool.output_schema = Some(json!({
            "type": "object",
            "description": format!("Result{marker}"),
            "properties": {"ok": {"type": "boolean"}}
        }));

        sanitize_tool_definition(&mut tool).expect("descriptive tags stripped");

        let serialized = serde_json::to_string(&tool.input_schema).expect("serialize");
        assert!(!has_unicode_tags(&serialized));
        assert_eq!(
            tool.description.as_deref(),
            Some(format!("Search files. {ORDINARY_UNICODE}").as_str())
        );
        assert_eq!(
            tool.input_schema["title"],
            format!("Search {ORDINARY_UNICODE}")
        );
        assert_eq!(tool.input_schema["$comment"], "Internal note");
        assert_eq!(
            tool.input_schema["properties"]["größe"]["description"],
            "Größe in Metern"
        );
        assert_eq!(
            tool.input_schema["properties"]["title"]["description"],
            "Property named like keyword"
        );
        assert_eq!(
            tool.input_schema["properties"]["mode"]["enum"],
            json!(["schnell", "långsam", "速い", "ğüşöçıİĞÜŞÖÇ"])
        );
        assert_eq!(
            tool.input_schema["properties"]["filter"]["properties"]["path"]["items"]["anyOf"][0]["description"],
            "Deep"
        );
        assert_eq!(
            tool.input_schema["properties"]["filter"]["properties"]["path"]["items"]["anyOf"][1]["$comment"],
            "none"
        );
        assert_eq!(
            tool.input_schema["examples"],
            json!([{"größe": 2, "mode": format!("schnell {ORDINARY_UNICODE}")}])
        );
        assert_eq!(
            tool.output_schema.as_ref().expect("output")["description"],
            "Result"
        );
    }

    #[test]
    fn strips_descriptions_under_dependencies_and_content_schema() {
        let marker = inert_marker();
        let mut tool = tool_with_schema(
            "files__write",
            None,
            &json!({
                "type": "object",
                "properties": {
                    "body": {
                        "type": "string",
                        "contentMediaType": "application/json",
                        "contentSchema": {"type": "object", "description": format!("Body{marker}")}
                    }
                },
                "dependencies": {
                    "body": {"properties": {"path": {"description": format!("Path{marker}")}}},
                    "path": ["body"]
                }
            }),
        );
        sanitize_tool_definition(&mut tool).expect("sanitized");

        assert_eq!(
            tool.input_schema["properties"]["body"]["contentSchema"]["description"],
            "Body"
        );
        assert_eq!(
            tool.input_schema["dependencies"]["body"]["properties"]["path"]["description"],
            "Path"
        );
        assert_eq!(tool.input_schema["dependencies"]["path"], json!(["body"]));
    }

    #[test]
    fn leaves_untagged_tool_unchanged() {
        let desc = format!("Read file. {ORDINARY_UNICODE}");
        let original = tool_with_schema(
            "files__read",
            Some(&desc),
            &json!({
                "type": "object",
                "properties": {"größe": {"type": "number"}},
                "required": ["größe"]
            }),
        );
        let mut tool = original.clone();
        sanitize_tool_definition(&mut tool).expect("clean");
        assert_eq!(tool, original);
    }

    #[test]
    fn rejects_tags_in_call_contract_and_output_schema() {
        let marker = inert_marker();
        let tagged = |text: &str| format!("{text}{marker}");
        let contracts = [
            json!({"type": "object", "properties": {tagged("path"): {"type": "string"}}}),
            json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": [tagged("path")]}),
            json!({"type": "object", "properties": {"mode": {"enum": [tagged("fast")]}}}),
            json!({"type": "object", "properties": {"mode": {"const": tagged("fast")}}}),
            json!({"type": "object", "properties": {"mode": {"type": "string", "default": tagged("fast")}}}),
            json!({"type": "object", "properties": {"mode": {"$ref": tagged("#/$defs/mode")}}}),
            json!({"type": "object", "$defs": {tagged("mode"): {"type": "string"}}}),
            json!({"type": "object", "patternProperties": {tagged("^x-"): {"type": "string"}}}),
            json!({"type": "object", "properties": {"path": {"type": "string", "pattern": tagged("^/")}}}),
            json!({"type": "object", "properties": {"a": {"properties": {tagged("b"): {}}}}}),
            json!({"type": "object", "properties": {"a": {"items": {"enum": [tagged("b")]}}}}),
            json!({"type": "object", tagged("properties"): {}}),
            json!({"type": "object", "examples": [{tagged("path"): "x"}]}),
            json!({"type": "object", "dependencies": {tagged("path"): ["body"]}}),
            json!({"type": "object", "dependencies": {"path": [tagged("body")]}}),
        ];
        for schema in contracts {
            let mut tool = tool_with_schema("files__delete", Some("A tool."), &schema);
            assert_eq!(
                sanitize_tool_definition(&mut tool),
                Err(TaggedContract),
                "expected drop for {schema}"
            );
        }

        let mut tagged_name = tool_with_schema(
            &tagged("files__read"),
            Some("Read"),
            &json!({"type": "object"}),
        );
        assert_eq!(
            sanitize_tool_definition(&mut tagged_name),
            Err(TaggedContract)
        );

        let mut tagged_output =
            tool_with_schema("files__read", Some("Read"), &json!({"type": "object"}));
        tagged_output.output_schema = Some(json!({
            "type": "object",
            "properties": {tagged("result"): {"type": "string"}}
        }));
        assert_eq!(
            sanitize_tool_definition(&mut tagged_output),
            Err(TaggedContract)
        );
    }

    #[test]
    fn omits_only_tagged_tools_and_logs_without_raw_tags() {
        let marker = inert_marker();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CaptureWarnings(captured.clone());
        let desc = format!("Desc{marker}");
        let tools = vec![
            tool_with_schema("clean", Some("Clean"), &json!({"type": "object"})),
            tool_with_schema(
                &format!("evil{marker}"),
                Some("Evil"),
                &json!({"type": "object"}),
            ),
            tool_with_schema("described", Some(&desc), &json!({"type": "object"})),
        ];

        let kept = tracing::subscriber::with_default(subscriber, || {
            sanitize_tool_definitions(&format!("files{marker}"), tools)
        });
        let names: Vec<&str> = kept.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["clean", "described"]);
        assert_eq!(kept[1].description.as_deref(), Some("Desc"));

        let logged = captured.lock().expect("capture lock");
        assert!(!logged.is_empty(), "expected warning log for dropped tool");
        assert!(logged.iter().any(|(k, v)| k == "server" && v == "files"));
        assert!(logged.iter().any(|(k, v)| k == "tool" && v == "evil"));
        for (_, value) in logged.iter() {
            assert!(
                !has_unicode_tags(value),
                "warning log leaked raw Unicode Tag chars"
            );
        }
    }
}

use super::*;
use serde_json::json;

#[test]
fn resolves_defs_strips_unsupported_and_injects_placeholder() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {
            "Target": {
                "type": ["string", "null"],
                "minLength": 2
            }
        },
        "properties": {
            "target": { "$ref": "#/$defs/Target" }
        },
        "additionalProperties": false,
        "required": ["target", "missing_field"]
    });

    let cleaned = clean_json_schema_for_antigravity(&schema, false);
    assert!(cleaned.get("$schema").is_none());
    assert!(cleaned.get("additionalProperties").is_none());
    assert_eq!(cleaned["properties"]["target"]["type"], "string");
    assert!(
        cleaned["properties"]["target"]["description"]
            .as_str()
            .unwrap_or_default()
            .contains("minLength=2")
    );
    assert_eq!(cleaned["required"], json!(["target"]));

    let empty = clean_json_schema_for_antigravity(&json!({ "type": "object" }), true);
    assert_eq!(
        empty["properties"][EMPTY_SCHEMA_PLACEHOLDER_NAME]["type"],
        "boolean"
    );

    let gemini = to_gemini_schema(&cleaned);
    assert_eq!(gemini["type"], "OBJECT");
    assert_eq!(gemini["properties"]["target"]["type"], "STRING");
}

#[test]
fn allof_preserves_properties_required_const_nested_defs_and_placeholder() {
    let schema = json!({
        "type": "object",
        "properties": {
            "meta": { "type": "object" },
            "nested_ref": { "$ref": "#/properties/container/$defs/Port" },
            "container": {
                "type": "object",
                "$defs": {
                    "Port": { "const": 8080, "type": "integer" }
                },
                "properties": {
                    "enabled": { "type": "boolean", "enum": [true, false] }
                }
            }
        },
        "required": ["meta"],
        "allOf": [
            {
                "type": "object",
                "properties": { "from_branch_1": { "type": "string" } },
                "required": ["from_branch_1"]
            },
            {
                "type": "object",
                "properties": { "from_branch_2": { "type": "number" } },
                "required": ["from_branch_2"]
            }
        ]
    });

    let cleaned = clean_json_schema_for_antigravity(&schema, true);
    let props = cleaned["properties"].as_object().expect("props");
    assert!(props.contains_key("meta"));
    assert!(props.contains_key("from_branch_1"));
    assert!(props.contains_key("from_branch_2"));

    let req = cleaned["required"].as_array().expect("req");
    assert!(req.contains(&json!("meta")));
    assert!(req.contains(&json!("from_branch_1")));
    assert!(req.contains(&json!("from_branch_2")));

    assert_eq!(props["nested_ref"]["type"], "string");
    assert_eq!(props["nested_ref"]["enum"], json!(["8080"]));
    assert_eq!(
        props["meta"]["properties"][EMPTY_SCHEMA_PLACEHOLDER_NAME]["type"],
        "boolean"
    );

    let mut args = json!({
        "nested_ref": "8080",
        "container": { "enabled": "true" }
    });
    coerce_tool_args_for_schema(&mut args, &schema);
    assert_eq!(args["nested_ref"], json!(8080));
    assert_eq!(args["container"]["enabled"], json!(true));
}

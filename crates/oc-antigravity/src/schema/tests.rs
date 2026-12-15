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

//! Four-phase JSON Schema cleaning and Gemini protobuf schema conversion for Antigravity.

mod clean;

#[cfg(test)]
mod tests;

use crate::constants::{EMPTY_SCHEMA_PLACEHOLDER_DESCRIPTION, EMPTY_SCHEMA_PLACEHOLDER_NAME};
use clean::resolve_and_clean;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

const UNSUPPORTED_KEYS: &[&str] = &[
    "$schema",
    "$id",
    "$anchor",
    "$dynamicRef",
    "$dynamicAnchor",
    "$vocabulary",
    "$comment",
    "additionalProperties",
    "unevaluatedProperties",
    "default",
    "examples",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "patternProperties",
    "propertyNames",
    "dependentRequired",
    "dependentSchemas",
    "if",
    "then",
    "else",
    "not",
    "contentMediaType",
    "contentEncoding",
    "readOnly",
    "writeOnly",
    "deprecated",
    "title",
    "$defs",
    "definitions",
];

const HINT_CONSTRAINTS: &[&str] = &[
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "pattern",
    "format",
    "multipleOf",
    "minItems",
    "maxItems",
    "uniqueItems",
];

/// Clean a JSON Schema for Antigravity / Cloud Code Assist tool declarations (keeps JSON types).
///
/// When `inject_empty_placeholder` is `true`, empty `object` parameter schemas receive
/// `_placeholder: boolean` (required by Claude tool schemas over Antigravity).
#[must_use]
pub fn clean_json_schema_for_antigravity(schema: &Value, inject_empty_placeholder: bool) -> Value {
    let mut defs = HashMap::new();
    collect_defs(schema, &mut defs);

    let mut visited = HashSet::new();
    let mut cleaned = resolve_and_clean(schema, &defs, &mut visited, 0);

    if inject_empty_placeholder {
        ensure_non_empty_object_schema(&mut cleaned);
    }
    sanitize_required_fields(&mut cleaned);
    cleaned
}

/// Convert a JSON Schema (already or freshly cleaned) into Gemini protobuf-style Schema
/// with uppercase `TYPE` enums (`OBJECT`, `STRING`, `NUMBER`, `INTEGER`, `BOOLEAN`, `ARRAY`).
#[must_use]
pub fn to_gemini_schema(schema: &Value) -> Value {
    let mut cleaned = clean_json_schema_for_antigravity(schema, false);
    uppercase_schema_types(&mut cleaned);
    cleaned
}

fn collect_defs(root: &Value, defs: &mut HashMap<String, Value>) {
    if let Some(obj) = root.as_object() {
        for key in ["$defs", "definitions"] {
            if let Some(Value::Object(map)) = obj.get(key) {
                for (name, val) in map {
                    defs.insert(format!("#/{key}/{name}"), val.clone());
                    defs.insert(name.clone(), val.clone());
                }
            }
        }
    }
}

fn ensure_non_empty_object_schema(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    let is_obj = obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("object"));
    if is_obj {
        let empty_props = obj
            .get("properties")
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty);
        if empty_props {
            obj.insert(
                "properties".to_owned(),
                json!({
                    EMPTY_SCHEMA_PLACEHOLDER_NAME: {
                        "type": "boolean",
                        "description": EMPTY_SCHEMA_PLACEHOLDER_DESCRIPTION
                    }
                }),
            );
            obj.insert(
                "required".to_owned(),
                json!([EMPTY_SCHEMA_PLACEHOLDER_NAME]),
            );
        }
    }
}

fn sanitize_required_fields(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if let Some(Value::Object(props)) = obj.get("properties").cloned()
        && let Some(Value::Array(req)) = obj.get_mut("required")
    {
        req.retain(|item| item.as_str().is_some_and(|k| props.contains_key(k)));
        if req.is_empty() {
            obj.remove("required");
        }
    } else if obj
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        obj.remove("required");
    }

    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        for val in props.values_mut() {
            sanitize_required_fields(val);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        sanitize_required_fields(items);
    }
}

fn uppercase_schema_types(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if let Some(Value::String(t)) = obj.get_mut("type") {
        let mapped = match t.to_ascii_lowercase().as_str() {
            "object" => "OBJECT",
            "string" => "STRING",
            "number" => "NUMBER",
            "integer" => "INTEGER",
            "boolean" => "BOOLEAN",
            "array" => "ARRAY",
            _ => "TYPE_UNSPECIFIED",
        };
        mapped.clone_into(t);
    }
    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        for val in props.values_mut() {
            uppercase_schema_types(val);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        uppercase_schema_types(items);
    }
}

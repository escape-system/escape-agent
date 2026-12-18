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
    collect_defs_recursive(root, "#", defs, 0);
}

fn collect_defs_recursive(
    node: &Value,
    pointer: &str,
    defs: &mut HashMap<String, Value>,
    depth: usize,
) {
    if depth > 24 {
        return;
    }
    match node {
        Value::Object(obj) => {
            for key in ["$defs", "definitions"] {
                if let Some(Value::Object(map)) = obj.get(key) {
                    for (name, val) in map {
                        let full_ptr = format!("{pointer}/{key}/{name}");
                        defs.insert(full_ptr, val.clone());
                        defs.entry(format!("#/{key}/{name}"))
                            .or_insert_with(|| val.clone());
                        defs.entry(name.clone()).or_insert_with(|| val.clone());
                    }
                }
            }
            for (k, v) in obj {
                let child_ptr = format!("{pointer}/{k}");
                collect_defs_recursive(v, &child_ptr, defs, depth + 1);
            }
        }
        Value::Array(arr) => {
            for (idx, item) in arr.iter().enumerate() {
                let child_ptr = format!("{pointer}/{idx}");
                collect_defs_recursive(item, &child_ptr, defs, depth + 1);
            }
        }
        _ => {}
    }
}

fn ensure_non_empty_object_schema(node: &mut Value) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        for val in props.values_mut() {
            ensure_non_empty_object_schema(val);
        }
    }
    if let Some(items) = obj.get_mut("items") {
        ensure_non_empty_object_schema(items);
    }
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

/// Coerce model tool-call string arguments back to their declared JSON schema types
/// when an upstream Gemini/Protobuf declaration forced non-string `enum`/`const` values
/// into strings.
pub fn coerce_tool_args_for_schema(args: &mut Value, original_schema: &Value) {
    let mut defs = HashMap::new();
    collect_defs(original_schema, &mut defs);
    let mut visited = HashSet::new();
    coerce_value_against_schema(args, original_schema, &defs, &mut visited, 0);
}

fn resolve_schema_ref<'a>(
    node: &'a Value,
    defs: &'a HashMap<String, Value>,
    visited: &mut HashSet<String>,
) -> &'a Value {
    let mut cur = node;
    for _ in 0..8 {
        let Some(ref_path) = cur.get("$ref").and_then(Value::as_str) else {
            break;
        };
        if !visited.insert(ref_path.to_owned()) {
            break;
        }
        if let Some(target) = defs
            .get(ref_path)
            .or_else(|| ref_path.rsplit('/').next().and_then(|k| defs.get(k)))
        {
            cur = target;
        } else {
            break;
        }
    }
    cur
}

fn find_property_schema<'a>(schema: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(prop) = schema.get("properties").and_then(|p| p.get(key)) {
        return Some(prop);
    }
    if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            if let Some(found) = find_property_schema(branch, key) {
                return Some(found);
            }
        }
    }
    for union_key in ["anyOf", "oneOf"] {
        if let Some(variants) = schema.get(union_key).and_then(Value::as_array) {
            for variant in variants {
                if let Some(found) = find_property_schema(variant, key) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn value_matches_non_string(item: &Value, s: &str) -> bool {
    match item {
        Value::Bool(b) => (s == "true" && *b) || (s == "false" && !*b),
        Value::Null => s == "null",
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                s.parse::<i64>().is_ok_and(|parsed| parsed == i)
            } else if let Some(u) = n.as_u64() {
                s.parse::<u64>().is_ok_and(|parsed| parsed == u)
            } else if let Some(f) = n.as_f64() {
                s.parse::<f64>().is_ok_and(|parsed| {
                    parsed.is_finite() && (parsed - f).abs() <= 1e-12 * f.abs().max(1.0)
                })
            } else {
                false
            }
        }
        _ => false,
    }
}

fn coerce_string_from_schema(s: &str, schema: &Value) -> Option<Value> {
    if let Some(const_val) = schema.get("const")
        && value_matches_non_string(const_val, s)
    {
        return Some(const_val.clone());
    }
    if let Some(arr) = schema.get("enum").and_then(Value::as_array) {
        for item in arr {
            if value_matches_non_string(item, s) {
                return Some(item.clone());
            }
        }
    }
    None
}

fn coerce_value_against_schema(
    val: &mut Value,
    schema: &Value,
    defs: &HashMap<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    let resolved = resolve_schema_ref(schema, defs, visited);
    match val {
        Value::Object(map) => {
            for (k, child) in map.iter_mut() {
                if let Some(prop_schema) = find_property_schema(resolved, k) {
                    coerce_value_against_schema(child, prop_schema, defs, visited, depth + 1);
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = resolved.get("items") {
                for item in items.iter_mut() {
                    coerce_value_against_schema(item, item_schema, defs, visited, depth + 1);
                }
            }
        }
        Value::String(s) => {
            if let Some(coerced) = coerce_string_from_schema(s, resolved) {
                *val = coerced;
                return;
            }
            for comb in ["allOf", "anyOf", "oneOf"] {
                if let Some(branches) = resolved.get(comb).and_then(Value::as_array) {
                    for branch in branches {
                        let branch_resolved = resolve_schema_ref(branch, defs, visited);
                        if let Some(coerced) = coerce_string_from_schema(s, branch_resolved) {
                            *val = coerced;
                            return;
                        }
                    }
                }
            }
        }
        _ => {}
    }
    if let Some(ref_path) = schema.get("$ref").and_then(Value::as_str) {
        visited.remove(ref_path);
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

//! Recursive JSON Schema resolution, combinator flattening, and constraint hint injection.

use super::{HINT_CONSTRAINTS, UNSUPPORTED_KEYS};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub(super) fn resolve_and_clean(
    node: &Value,
    defs: &HashMap<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) -> Value {
    if depth > 24 {
        return json!({ "type": "object" });
    }
    let Some(obj) = node.as_object() else {
        return node.clone();
    };

    if let Some(Value::String(ref_path)) = obj.get("$ref") {
        return resolve_ref_node(obj, ref_path, defs, visited, depth);
    }

    let mut out = Map::new();
    apply_type_field(obj, &mut out);
    apply_const_and_combinators(obj, &mut out, defs, visited, depth);

    let mut hints = Vec::new();
    for (k, v) in obj {
        if k == "type"
            || k == "const"
            || k == "anyOf"
            || k == "oneOf"
            || k == "allOf"
            || UNSUPPORTED_KEYS.contains(&k.as_str())
        {
            continue;
        }
        if HINT_CONSTRAINTS.contains(&k.as_str()) {
            hints.push(format!("{k}={v}"));
            continue;
        }
        clean_property_entry(k, v, &mut out, defs, visited, depth);
    }
    append_constraint_hints(&mut out, &hints);

    Value::Object(out)
}

fn resolve_ref_node(
    obj: &Map<String, Value>,
    ref_path: &str,
    defs: &HashMap<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) -> Value {
    if !visited.insert(ref_path.to_owned()) {
        return json!({ "type": "object", "description": format!("Recursive reference ({ref_path})") });
    }
    let resolved = defs
        .get(ref_path)
        .or_else(|| ref_path.rsplit('/').next().and_then(|k| defs.get(k)))
        .cloned();
    let out = if let Some(target) = resolved {
        let mut base = resolve_and_clean(&target, defs, visited, depth + 1);
        if let Some(desc) = obj.get("description").and_then(Value::as_str)
            && let Some(base_obj) = base.as_object_mut()
        {
            base_obj
                .entry("description".to_owned())
                .or_insert_with(|| Value::String(desc.to_owned()));
        }
        base
    } else {
        json!({ "type": "string" })
    };
    visited.remove(ref_path);
    out
}

fn apply_const_and_combinators(
    obj: &Map<String, Value>,
    out: &mut Map<String, Value>,
    defs: &HashMap<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) {
    if let Some(const_val) = obj.get("const") {
        let const_str = match const_val {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        // Gemini/Protobuf enum fields only accept strings, so `const` normalizes to a
        // single-value string enum matching `clean_property_entry("enum", ...)`.
        out.insert(
            "enum".to_owned(),
            Value::Array(vec![Value::String(const_str)]),
        );
        out.insert("type".to_owned(), Value::String("string".to_owned()));
    }

    for union_key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(variants)) = obj.get(union_key)
            && let Some(merged) = flatten_union_variants(variants, defs, visited, depth)
            && let Some(merged_obj) = merged.as_object()
        {
            for (k, v) in merged_obj {
                out.insert(k.clone(), v.clone());
            }
        }
    }

    if let Some(Value::Array(branches)) = obj.get("allOf") {
        for branch in branches {
            let cleaned_branch = resolve_and_clean(branch, defs, visited, depth + 1);
            if let Some(b_obj) = cleaned_branch.as_object() {
                for (k, v) in b_obj {
                    if k == "properties"
                        && let Some(Value::Object(existing_props)) = out.get_mut("properties")
                        && let Some(b_props) = v.as_object()
                    {
                        for (pk, pv) in b_props {
                            existing_props.insert(pk.clone(), pv.clone());
                        }
                        continue;
                    }
                    if k == "required"
                        && let Some(b_req) = v.as_array()
                    {
                        merge_required_array(out, b_req);
                        continue;
                    }
                    out.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
}

fn merge_required_array(out: &mut Map<String, Value>, items: &[Value]) {
    let existing = out
        .entry("required".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(arr) = existing.as_array_mut() else {
        *existing = Value::Array(items.to_vec());
        return;
    };
    for item in items {
        if !arr.contains(item) {
            arr.push(item.clone());
        }
    }
}

fn apply_type_field(obj: &Map<String, Value>, out: &mut Map<String, Value>) {
    let Some(type_val) = obj.get("type") else {
        return;
    };
    match type_val {
        Value::String(s) => {
            out.insert("type".to_owned(), Value::String(s.clone()));
        }
        Value::Array(arr) => {
            let first = arr
                .iter()
                .filter_map(Value::as_str)
                .find(|s| *s != "null")
                .unwrap_or("string");
            out.insert("type".to_owned(), Value::String(first.to_owned()));
        }
        _ => {}
    }
}

fn clean_property_entry(
    key: &str,
    val: &Value,
    out: &mut Map<String, Value>,
    defs: &HashMap<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) {
    match key {
        "properties" => {
            if let Some(props) = val.as_object() {
                let mut cleaned_props = Map::new();
                for (pk, pv) in props {
                    cleaned_props
                        .insert(pk.clone(), resolve_and_clean(pv, defs, visited, depth + 1));
                }
                if let Some(Value::Object(existing)) = out.get_mut("properties") {
                    for (pk, pv) in cleaned_props {
                        existing.insert(pk, pv);
                    }
                } else {
                    out.insert("properties".to_owned(), Value::Object(cleaned_props));
                }
            }
        }
        "required" => {
            if let Some(arr) = val.as_array() {
                merge_required_array(out, arr);
            }
        }
        "items" => {
            if let Some(arr) = val.as_array() {
                if let Some(first) = arr.first() {
                    out.insert(
                        "items".to_owned(),
                        resolve_and_clean(first, defs, visited, depth + 1),
                    );
                }
            } else {
                out.insert(
                    "items".to_owned(),
                    resolve_and_clean(val, defs, visited, depth + 1),
                );
            }
        }
        "enum" => {
            if let Some(arr) = val.as_array() {
                let converted: Vec<Value> = arr
                    .iter()
                    .map(|item| match item {
                        Value::String(s) => Value::String(s.clone()),
                        other => Value::String(other.to_string()),
                    })
                    .collect();
                // Protobuf/Gemini `enum` values are always strings; keep `type` consistent
                // when upstream schema originally tagged an integer/number enum.
                if !converted.is_empty() {
                    out.insert("type".to_owned(), Value::String("string".to_owned()));
                }
                out.insert("enum".to_owned(), Value::Array(converted));
            }
        }
        _ => {
            out.insert(key.to_owned(), val.clone());
        }
    }
}

fn append_constraint_hints(out: &mut Map<String, Value>, hints: &[String]) {
    if hints.is_empty() {
        return;
    }
    let existing_desc = out
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let hint_str = format!("Constraints: {}", hints.join(", "));
    let combined = if existing_desc.is_empty() {
        hint_str
    } else {
        format!("{existing_desc} ({hint_str})")
    };
    out.insert("description".to_owned(), Value::String(combined));
}

fn flatten_union_variants(
    variants: &[Value],
    defs: &HashMap<String, Value>,
    visited: &mut HashSet<String>,
    depth: usize,
) -> Option<Value> {
    let non_null: Vec<&Value> = variants
        .iter()
        .filter(|v| v.get("type").and_then(Value::as_str) != Some("null"))
        .collect();
    let candidate = non_null.first().copied().or_else(|| variants.first())?;
    let mut cleaned = resolve_and_clean(candidate, defs, visited, depth + 1);
    if non_null.len() > 1
        && let Some(obj) = cleaned.as_object_mut()
    {
        let existing = obj
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let summary = format!("Accepts {} alternative schemas", non_null.len());
        let desc = if existing.is_empty() {
            summary
        } else {
            format!("{existing} ({summary})")
        };
        obj.insert("description".to_owned(), Value::String(desc));
    }
    Some(cleaned)
}

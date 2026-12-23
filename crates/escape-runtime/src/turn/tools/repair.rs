//! Centralized schema-guided tool input repair pass.
//!
//! Normalizes common LLM tool-calling artifacts before authorization and tool
//! execution:
//! - Stringified primitives (`"true"`, `"42"`) and JSON-encoded arrays/objects
//!   (bounded to depth 6).
//! - Optional `null` or empty-string `""` properties emitted by strict/grammar
//!   decoders (e.g. Fireworks `DeepSeek` routers that populate every property in
//!   `schema.properties` with zero or schema-minimum values).
//! - Empty elements inside optional string arrays (`[""]` -> `[]`).
//! - Strict-schema all-keys filler neutralization (for example `subagent`
//!   receiving `"partitions": 2, "partition_index": 0, "partition_count": 2`
//!   together with `sessionID`, or `"role": "worker"` + `"spawn": {"allow": false}`
//!   when spawning `organizer`/`foreman`).

use std::collections::HashSet;

use serde_json::{Map, Value};

const MAX_REPAIR_DEPTH: usize = 6;

/// Repair `input` in-place using `schema` (when available) and tool-specific
/// grammar-filler safeguards.
pub(in crate::turn) fn repair_tool_input(
    tool: &str,
    schema: Option<&Value>,
    input: &mut Map<String, Value>,
) {
    // Detect strict-schema all-keys filler BEFORE stripping empty optional
    // strings, because empty optional strings are the primary signal that a
    // grammar decoder filled every key in `schema.properties`.
    let filler_detected = is_strict_schema_filler(tool, schema, input);

    if let Some(schema) = schema {
        coerce_object(input, schema, 0);
    }

    neutralize_tool_filler(tool, input, filler_detected);
}

fn required_set(schema: &Value) -> HashSet<&str> {
    schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn schema_has_type(prop_schema: &Value, expected: &str) -> bool {
    match prop_schema.get("type") {
        Some(Value::String(kind)) if kind == expected => return true,
        Some(Value::Array(kinds)) if kinds.iter().any(|v| v.as_str() == Some(expected)) => {
            return true;
        }
        _ => {}
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(variants) = prop_schema.get(key).and_then(Value::as_array)
            && variants.iter().any(|v| schema_has_type(v, expected))
        {
            return true;
        }
    }
    false
}

fn is_empty_meaningful_field(key: &str) -> bool {
    matches!(
        key,
        "newString" | "new_string" | "replace" | "replacement" | "content" | "patch" | "text"
    )
}

fn is_filler_value(val: &Value, prop_schema: Option<&Value>) -> bool {
    match val {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(arr) => {
            arr.is_empty()
                || arr
                    .iter()
                    .all(|v| v.as_str().is_some_and(|s| s.trim().is_empty()))
        }
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                if u == 0 {
                    return true;
                }
                if let Some(min) = prop_schema
                    .and_then(|s| s.get("minimum"))
                    .and_then(Value::as_u64)
                {
                    return u == min;
                }
            }
            if let Some(i) = n.as_i64() {
                if i == 0 {
                    return true;
                }
                if let Some(min) = prop_schema
                    .and_then(|s| s.get("minimum"))
                    .and_then(Value::as_i64)
                {
                    return i == min;
                }
            }
            false
        }
        Value::Object(map) => {
            let sub_props = prop_schema
                .and_then(|s| s.get("properties"))
                .and_then(Value::as_object);
            map.is_empty()
                || map.iter().all(|(k, v)| {
                    let sub_schema = sub_props.and_then(|p| p.get(k));
                    is_filler_value(v, sub_schema)
                        || sub_schema
                            .and_then(|s| s.get("enum"))
                            .and_then(Value::as_array)
                            .and_then(|e| e.first())
                            .is_some_and(|first| first == v)
                })
        }
        Value::Bool(true) => false,
    }
}

/// Heuristic for grammar-constrained providers (e.g. Fireworks AI) that
/// materialize almost every optional field in a tool's schema with default /
/// zero / minimum values.
fn is_strict_schema_filler(tool: &str, schema: Option<&Value>, input: &Map<String, Value>) -> bool {
    if let Some(schema) = schema
        && let Some(props) = schema.get("properties").and_then(Value::as_object)
    {
        let required = required_set(schema);
        let optional_keys: Vec<&String> = props
            .keys()
            .filter(|k| *k != "expectation" && !required.contains(k.as_str()))
            .collect();
        if optional_keys.len() >= 5 {
            let mut present = 0_usize;
            let mut filler = 0_usize;
            for key in &optional_keys {
                if let Some(val) = input.get(*key) {
                    present += 1;
                    if is_filler_value(val, props.get(*key)) {
                        filler += 1;
                    }
                }
            }
            // At least 75% of optional schema fields supplied and at least 3 are
            // empty/zero/false/minimum fillers.
            if present * 4 >= optional_keys.len() * 3 && filler >= 3 {
                return true;
            }
        }
    }

    // Schema-less fallback for `subagent` calls when `strip_expectation` is
    // invoked directly without a registry schema.
    if tool == "subagent" {
        let empty_opt_strings = ["model", "key", "lane", "group", "sessionID", "description"]
            .iter()
            .filter(|k| {
                input
                    .get(**k)
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.trim().is_empty())
            })
            .count();
        let has_empty_arrays = ["allow_peers", "capabilities"]
            .iter()
            .filter(|k| {
                input
                    .get(**k)
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            })
            .count();
        if empty_opt_strings + has_empty_arrays >= 3 {
            return true;
        }
    }
    false
}

fn coerce_object(map: &mut Map<String, Value>, schema: &Value, depth: usize) {
    if depth >= MAX_REPAIR_DEPTH {
        return;
    }
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    let required = required_set(schema);
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(prop_schema) = props.get(&key) else {
            continue;
        };
        let is_req = required.contains(key.as_str());
        let Some(value) = map.get_mut(&key) else {
            continue;
        };

        coerce_value(value, prop_schema, depth + 1);

        let should_remove = !is_req
            && match value {
                Value::Null => true,
                Value::String(s) if s.trim().is_empty() && !is_empty_meaningful_field(&key) => true,
                _ => false,
            };
        if should_remove {
            map.remove(&key);
        }
    }
}

fn coerce_value(value: &mut Value, prop_schema: &Value, depth: usize) {
    if depth >= MAX_REPAIR_DEPTH {
        return;
    }
    if let Value::String(raw) = value {
        let trimmed = raw.trim();
        if schema_has_type(prop_schema, "boolean") {
            if trimmed.eq_ignore_ascii_case("true") {
                *value = Value::Bool(true);
                return;
            }
            if trimmed.eq_ignore_ascii_case("false") {
                *value = Value::Bool(false);
                return;
            }
        }
        if schema_has_type(prop_schema, "integer")
            && !trimmed.is_empty()
            && let Ok(parsed) = trimmed.parse::<i64>()
        {
            *value = Value::Number(parsed.into());
            return;
        }
        if schema_has_type(prop_schema, "number")
            && !trimmed.is_empty()
            && let Ok(parsed) = trimmed.parse::<f64>()
            && let Some(num) = serde_json::Number::from_f64(parsed)
        {
            *value = Value::Number(num);
            return;
        }
        if schema_has_type(prop_schema, "array")
            && trimmed.starts_with('[')
            && trimmed.ends_with(']')
            && let Ok(parsed @ Value::Array(_)) = serde_json::from_str::<Value>(trimmed)
        {
            *value = parsed;
        } else if schema_has_type(prop_schema, "object")
            && trimmed.starts_with('{')
            && trimmed.ends_with('}')
            && let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(trimmed)
        {
            *value = parsed;
        }
    }

    match value {
        Value::Object(nested) => coerce_object(nested, prop_schema, depth),
        Value::Array(items) => {
            if let Some(item_schema) = prop_schema.get("items") {
                for item in items.iter_mut() {
                    coerce_value(item, item_schema, depth + 1);
                }
                if schema_has_type(item_schema, "string") {
                    items.retain(|item| item.as_str().is_none_or(|text| !text.trim().is_empty()));
                }
            }
        }
        _ => {}
    }
}

fn u64_field(map: &Map<String, Value>, key: &str) -> Option<u64> {
    map.get(key).and_then(Value::as_u64)
}

fn neutralize_tool_filler(tool: &str, input: &mut Map<String, Value>, filler: bool) {
    match tool {
        "subagent" => neutralize_subagent_filler(input, filler),
        "box_write" | "box_edit" | "box_meta" => {
            if u64_field(input, "expected_revision") == Some(0)
                || (filler && u64_field(input, "expected_revision") == Some(1))
            {
                input.remove("expected_revision");
            }
            if filler
                && input
                    .get("tags")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
            {
                input.remove("tags");
            }
        }
        "box_read" => {
            if u64_field(input, "limit") == Some(0)
                || (filler && u64_field(input, "limit") == Some(1))
            {
                input.remove("limit");
            }
        }
        "digest" => {
            if u64_field(input, "max_tokens") == Some(0)
                || (filler && u64_field(input, "max_tokens") == Some(1))
            {
                input.remove("max_tokens");
            }
        }
        "job" => {
            let action = input
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if action == "queue" && filler {
                if u64_field(input, "delay_ms") == Some(0) {
                    input.remove("delay_ms");
                }
                if input.get("at_ms").and_then(Value::as_i64) == Some(0) {
                    input.remove("at_ms");
                }
                if matches!(u64_field(input, "every_ms"), Some(0 | 1)) {
                    input.remove("every_ms");
                }
                if matches!(u64_field(input, "max_runs"), Some(0 | 1)) {
                    input.remove("max_runs");
                }
                if u64_field(input, "timeout_ms") == Some(0) {
                    input.remove("timeout_ms");
                }
            }
        }
        "read" => {
            if u64_field(input, "offset") == Some(0) {
                input.remove("offset");
            }
            if u64_field(input, "limit") == Some(0) {
                input.remove("limit");
            }
        }
        "grep" => {
            if u64_field(input, "max_filesize") == Some(0)
                || (filler && u64_field(input, "max_filesize") == Some(1))
            {
                input.remove("max_filesize");
            }
        }
        "webfetch" | "websearch" => {
            if u64_field(input, "timeout") == Some(0)
                || (filler && u64_field(input, "timeout") == Some(1))
            {
                input.remove("timeout");
            }
            if u64_field(input, "numResults") == Some(0)
                || (filler && u64_field(input, "numResults") == Some(1))
            {
                input.remove("numResults");
            }
        }
        "code_intel" | "code_map" if filler => {
            let op = input
                .get("operation")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let p = u64_field(input, "partitions");
            let idx = u64_field(input, "partition_index");
            if op != "pack_task" || matches!((p, idx), (Some(0 | 1), _) | (Some(2), Some(0))) {
                input.remove("partitions");
                input.remove("partition_index");
            }
        }
        _ => {}
    }
}

fn neutralize_subagent_filler(input: &mut Map<String, Value>, filler: bool) {
    let has_session_id = input
        .get("sessionID")
        .or_else(|| input.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| {
            !matches!(
                s.to_ascii_lowercase().as_str(),
                "" | "none" | "null" | "undefined" | "new"
            )
        });

    // Always strip 0/1 non-partition counts; they never request partitioning.
    if matches!(u64_field(input, "partitions"), Some(0 | 1)) {
        input.remove("partitions");
    }
    if matches!(u64_field(input, "partition_count"), Some(0 | 1)) {
        input.remove("partition_count");
    }
    if u64_field(input, "partition_index") == Some(0)
        && !input.contains_key("partitions")
        && !input.contains_key("partition_count")
    {
        input.remove("partition_index");
    }

    // Grammar-constrained decoders (Fireworks DeepSeek) emit ALL THREE
    // partition keys at their schema minimums (`partitions: 2,
    // partition_index: 0, partition_count: 2`) on every `subagent` call.
    // On `sessionID` continuation this caused an unrecoverable error loop;
    // on fresh spawn it silently launched concurrent ripwire partitions and
    // sliced tasks the caller never asked to partition.
    let p = u64_field(input, "partitions");
    let idx = u64_field(input, "partition_index");
    let count = u64_field(input, "partition_count");
    let triple_min_filler = p == Some(2) && idx == Some(0) && count == Some(2);
    let session_filler_partitions = has_session_id
        && filler
        && matches!(p, None | Some(2))
        && matches!(idx, None | Some(0))
        && matches!(count, None | Some(2));
    if (triple_min_filler && (has_session_id || filler)) || session_filler_partitions {
        input.remove("partitions");
        input.remove("partition_index");
        input.remove("partition_count");
    }

    if !has_session_id
        && input
            .get("allow_peers")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
    {
        input.remove("allow_peers");
    }
    if input
        .get("capabilities")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        input.remove("capabilities");
    }

    if filler {
        let agent = input
            .get("agent")
            .and_then(Value::as_str)
            .map(|a| escape_config::normalize_agent_id(a).to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(agent.as_str(), "organizer" | "foreman")
            && input.get("role").and_then(Value::as_str) == Some("worker")
        {
            input.remove("role");
        }
        if let Some(spawn_obj) = input.get_mut("spawn").and_then(Value::as_object_mut) {
            if spawn_obj.get("max_depth").and_then(Value::as_u64) == Some(0) {
                spawn_obj.remove("max_depth");
            }
            let allow_false = spawn_obj.get("allow").and_then(Value::as_bool) == Some(false);
            let attach_filler = matches!(
                spawn_obj.get("attach").and_then(Value::as_str),
                None | Some("child" | "peer")
            );
            if (allow_false && attach_filler && !spawn_obj.contains_key("max_depth"))
                || spawn_obj.is_empty()
            {
                input.remove("spawn");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn subagent_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent": { "type": "string" },
                "description": { "type": "string" },
                "prompt": { "type": "string" },
                "model": { "type": "string" },
                "key": { "type": "string" },
                "sessionID": { "type": "string" },
                "force_new": { "type": "boolean" },
                "background": { "type": "boolean" },
                "role": { "type": "string", "enum": ["worker", "coordinator"] },
                "spawn": {
                    "type": "object",
                    "properties": {
                        "allow": { "type": "boolean" },
                        "max_depth": { "type": "integer", "minimum": 0 },
                        "attach": { "type": "string", "enum": ["peer", "parent", "child"] }
                    }
                },
                "lane": { "type": "string" },
                "group": { "type": "string" },
                "partitions": { "type": "integer", "minimum": 2, "maximum": 16 },
                "partition_index": { "type": "integer", "minimum": 0, "maximum": 15 },
                "partition_count": { "type": "integer", "minimum": 2, "maximum": 16 },
                "allow_peers": { "type": "array", "items": { "type": "string" } },
                "capabilities": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["prompt"]
        })
    }

    #[test]
    fn fireworks_session_id_continuation_strips_partition_and_empty_fillers() {
        let mut input = json!({
            "agent": "general",
            "allow_peers": [],
            "background": true,
            "capabilities": [],
            "description": "resume worker",
            "force_new": false,
            "group": "",
            "key": "",
            "lane": "",
            "model": "",
            "partition_count": 2,
            "partition_index": 0,
            "partitions": 2,
            "prompt": "continue task",
            "role": "worker",
            "sessionID": "ses_abc123",
            "spawn": { "allow": false, "attach": "child", "max_depth": 0 }
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);

        assert_eq!(input.get("sessionID"), Some(&json!("ses_abc123")));
        assert!(!input.contains_key("partitions"));
        assert!(!input.contains_key("partition_index"));
        assert!(!input.contains_key("partition_count"));
        assert!(!input.contains_key("model"));
        assert!(!input.contains_key("key"));
        assert!(!input.contains_key("lane"));
        assert!(!input.contains_key("group"));
        assert!(!input.contains_key("spawn"));
        assert!(!input.contains_key("capabilities"));
    }

    #[test]
    fn fireworks_fresh_spawn_strips_accidental_partitions_and_preserves_organizer_role() {
        let mut input = json!({
            "agent": "organizer",
            "allow_peers": [],
            "background": true,
            "capabilities": [],
            "description": "phase 1",
            "force_new": false,
            "group": "",
            "key": "",
            "lane": "",
            "model": "",
            "partition_count": 2,
            "partition_index": 0,
            "partitions": 2,
            "prompt": "coordinate wave",
            "role": "worker",
            "sessionID": "",
            "spawn": { "allow": false, "attach": "child", "max_depth": 0 }
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);

        assert!(!input.contains_key("partitions"));
        assert!(!input.contains_key("partition_index"));
        assert!(!input.contains_key("partition_count"));
        assert!(
            !input.contains_key("role"),
            "organizer must not be downgraded to worker"
        );
        assert!(
            !input.contains_key("spawn"),
            "organizer must not lose spawn permission"
        );
        assert!(!input.contains_key("sessionID"));
        assert!(!input.contains_key("allow_peers"));
    }

    #[test]
    fn explicit_non_filler_partition_with_session_id_is_preserved_for_validation() {
        let mut input = json!({
            "sessionID": "ses_abc123",
            "prompt": "continue",
            "partitions": 3
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);
        assert_eq!(input.get("partitions"), Some(&json!(3)));
    }

    #[test]
    fn explicit_fresh_auto_partition_is_preserved() {
        let mut input = json!({
            "agent": "general",
            "description": "fanout",
            "prompt": "audit crate",
            "partitions": 2,
            "background": true
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);
        assert_eq!(input.get("partitions"), Some(&json!(2)));
    }

    #[test]
    fn coerces_stringified_primitives_and_strips_empty_array_elements() {
        let schema = json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer" },
                "include_models": { "type": "boolean" },
                "urls": { "type": "array", "items": { "type": "string" } },
                "provider": { "type": "string" }
            },
            "required": ["query"]
        });
        let mut input = json!({
            "query": "rust",
            "limit": "25",
            "include_models": "true",
            "urls": "[\"https://example.com\", \"\"]",
            "provider": ""
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("custom", Some(&schema), &mut input);
        assert_eq!(input.get("limit"), Some(&json!(25)));
        assert_eq!(input.get("include_models"), Some(&json!(true)));
        assert_eq!(input.get("urls"), Some(&json!(["https://example.com"])));
        assert!(!input.contains_key("provider"));
    }
}

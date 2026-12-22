//! JSON Schema normalization for MCP tool `input_schema` payloads.
//!
//! `schemars` emits documented unit Rust enums as `$ref -> $defs -> oneOf` of
//! `{type: "string", const: X, description?}` entries — roughly 9× larger than
//! an equivalent `enum` and rejected by strict validators such as Moonshot.
//! [`collapse_const_unions`] collapses only provably equivalent string-const
//! unions, inlines leaf string-enum `$defs`, and prunes unreferenced `$defs`
//! while preserving instance data, pre-`const` dialects (draft-00..04),
//! draft-06/07 `$ref` siblings, and identity-bearing definitions.

use std::collections::HashSet;

use serde_json::{Map, Value};

/// Normalize an MCP tool `input_schema` in place, returning `true` if changed.
pub fn normalize_input_schema(schema: &mut Value) -> bool {
    if !schema.is_object() {
        return false;
    }
    collapse_const_unions(schema)
}

/// Collapse `oneOf`/`anyOf` unions whose members are all string `const`s into
/// a single `{type: "string", enum: [...]}`, folding per-variant descriptions
/// into the enclosing description, then inline and prune trivial `$defs`.
///
/// Anything not provably equivalent is left untouched: genuine unions, refs
/// with conflicting siblings, identity-bearing defs, sibling-carrying refs
/// under draft-06/07 (where `$ref` siblings are ignored), and anything
/// declaring a dialect that predates `const` (draft-00..04, where a `const`
/// member means only `type: "string"`).
pub fn collapse_const_unions(schema: &mut Value) -> bool {
    if dialect_predates_const(schema) {
        return false;
    }
    let mut changed = collapse_node(schema);
    if inline_trivial_defs(schema) {
        changed = true;
    }
    changed
}

fn dialect_predates_const(schema: &Value) -> bool {
    schema
        .get("$schema")
        .and_then(Value::as_str)
        .is_some_and(|dialect| {
            ["draft-00", "draft-01", "draft-02", "draft-03", "draft-04"]
                .iter()
                .any(|old| dialect.contains(old))
        })
}

fn ref_siblings_ignored(schema: &Value) -> bool {
    schema
        .get("$schema")
        .and_then(Value::as_str)
        .is_some_and(|dialect| dialect.contains("draft-06") || dialect.contains("draft-07"))
}

fn collapse_node(node: &mut Value) -> bool {
    // The root or an embedded resource may declare a pre-`const` dialect.
    if dialect_predates_const(node) {
        return false;
    }
    let mut changed = false;
    if let Value::Object(obj) = node {
        for key in ["oneOf", "anyOf"] {
            // Inserting `type`/`enum` must not clobber sibling constraints;
            // this also limits collapsing to one union per node (the first
            // inserts `enum`, so the second stays as a sibling).
            let compatible = !obj.contains_key("enum")
                && obj.get("type").is_none_or(|t| t.as_str() == Some("string"));
            if !compatible {
                continue;
            }
            if let Some(collapsed) = try_collapse_union(obj, key) {
                obj.remove(key);
                let existing = obj
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                obj.insert("type".to_owned(), Value::String("string".to_owned()));
                obj.insert("enum".to_owned(), Value::Array(collapsed.values));
                if let Some(merged) = merge_descriptions(existing, &collapsed.descriptions) {
                    obj.insert("description".to_owned(), Value::String(merged));
                }
                changed = true;
            }
        }
        for_each_subschema_mut(obj, &mut |child| {
            if collapse_node(child) {
                changed = true;
            }
        });
    }
    changed
}

/// Visit each child of `obj` in a subschema position. Mutating walks must not
/// descend into instance data (`default`/`examples`/`const`/`enum` values),
/// which may look like schemas but must pass through verbatim.
fn for_each_subschema_mut(obj: &mut Map<String, Value>, f: &mut dyn FnMut(&mut Value)) {
    for (key, value) in obj {
        match key.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                if let Value::Object(map) = value {
                    for child in map.values_mut() {
                        f(child);
                    }
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                if let Value::Array(members) = value {
                    for child in members {
                        f(child);
                    }
                }
            }
            "items"
            | "additionalItems"
            | "additionalProperties"
            | "unevaluatedItems"
            | "unevaluatedProperties"
            | "contains"
            | "propertyNames"
            | "not"
            | "if"
            | "then"
            | "else" => match value {
                // draft-07 `items` takes an array of schemas.
                Value::Array(members) => {
                    for child in members {
                        f(child);
                    }
                }
                child => f(child),
            },
            _ => {}
        }
    }
}

struct CollapsedUnion {
    values: Vec<Value>,
    descriptions: Vec<String>,
}

/// If `obj[key]` is an array where every member is a bare `{type:"string",
/// const:X, description?}`, return the collected consts and descriptions.
fn try_collapse_union(obj: &Map<String, Value>, key: &str) -> Option<CollapsedUnion> {
    let members = obj.get(key)?.as_array()?;
    if members.is_empty() {
        return None;
    }

    let mut values = Vec::with_capacity(members.len());
    let mut descriptions = Vec::new();
    let mut seen = HashSet::new();
    for member in members {
        let member = member.as_object()?;
        let allowed = member
            .keys()
            .all(|k| matches!(k.as_str(), "type" | "const" | "description"));
        if !allowed {
            return None;
        }
        if member.get("type").and_then(Value::as_str) != Some("string") {
            return None;
        }
        let konst = member.get("const")?;
        let konst_str = konst.as_str()?;
        if !seen.insert(konst_str.to_owned()) {
            // A duplicated const matches two oneOf branches, which oneOf
            // rejects and an enum cannot express; an anyOf duplicate is
            // just dropped.
            if key == "oneOf" {
                return None;
            }
            continue;
        }
        values.push(konst.clone());
        if let Some(d) = member.get("description").and_then(Value::as_str) {
            descriptions.push(format!("{konst_str}: {d}"));
        }
    }

    Some(CollapsedUnion {
        values,
        descriptions,
    })
}

fn merge_descriptions(existing: Option<String>, variant_descs: &[String]) -> Option<String> {
    let variants = if variant_descs.is_empty() {
        None
    } else {
        Some(format!("One of: {}", variant_descs.join("; ")))
    };
    match (existing, variants) {
        (Some(base), Some(v)) => Some(format!("{base}. {v}")),
        (Some(base), None) => Some(base),
        (None, Some(v)) => Some(v),
        (None, None) => None,
    }
}

/// Inline `$defs` entries that are leaf string enums at their `$ref` sites,
/// then drop defs nothing references anymore.
fn inline_trivial_defs(schema: &mut Value) -> bool {
    let Some(defs) = schema.get("$defs").and_then(Value::as_object).cloned() else {
        return false;
    };

    let inlinable: Map<String, Value> = defs
        .iter()
        .filter(|(_, def)| is_leaf_string_enum(def))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if inlinable.is_empty() {
        return false;
    }

    let mut changed = false;
    inline_refs_scoped(
        schema,
        &inlinable,
        ref_siblings_ignored(schema),
        &mut changed,
        true,
        false,
    );

    let still_used = collect_used_defs(schema);
    let mut remove_defs = false;
    if let Some(Value::Object(defs_obj)) = schema.get_mut("$defs") {
        let len_before = defs_obj.len();
        defs_obj.retain(|name, _| still_used.contains(name));
        if defs_obj.len() != len_before {
            changed = true;
        }
        remove_defs = defs_obj.is_empty();
    }
    if remove_defs && let Some(root) = schema.as_object_mut() {
        root.remove("$defs");
    }
    changed
}

fn is_leaf_string_enum(def: &Value) -> bool {
    let Some(obj) = def.as_object() else {
        return false;
    };
    obj.get("type").and_then(Value::as_str) == Some("string")
        && obj.get("enum").is_some_and(Value::is_array)
        && !obj.contains_key("$ref")
        && !obj.contains_key("$defs")
        // Copying an identity keyword to the ref site would change how
        // anchor-based references resolve, and copying a redeclared
        // `$schema` would pull the ref's siblings into another dialect.
        && !contains_identity_keyword(def)
        && !contains_key_deep(def, "$schema")
}

fn contains_identity_keyword(node: &Value) -> bool {
    ["$id", "$anchor", "$dynamicAnchor", "$recursiveAnchor"]
        .iter()
        .any(|key| contains_key_deep(node, key))
}

fn contains_key_deep(node: &Value, key: &str) -> bool {
    match node {
        Value::Object(obj) => {
            obj.contains_key(key) || obj.values().any(|v| contains_key_deep(v, key))
        }
        Value::Array(arr) => arr.iter().any(|v| contains_key_deep(v, key)),
        _ => false,
    }
}

fn inline_refs_scoped(
    node: &mut Value,
    inlinable: &Map<String, Value>,
    legacy_refs: bool,
    changed: &mut bool,
    is_root: bool,
    in_nested_resource: bool,
) {
    let Value::Object(obj) = node else {
        return;
    };
    // A non-root `$id` (or a redeclared `$schema`) starts a new schema
    // resource: `#/$defs/...` below it no longer resolves against the
    // root's defs.
    let in_nested_resource = in_nested_resource
        || (!is_root && (obj.contains_key("$id") || obj.contains_key("$schema")));
    // `$ref` siblings still apply under draft 2020-12 (schemars emits
    // `{$ref, default, description}`), so they are merged with the target;
    // a ref whose siblings conflict with it stays in place, and
    // collect_used_defs keeps its target alive. Draft-06/07 instead ignore
    // `$ref` siblings entirely, so merging would activate dead keywords
    // there; only bare refs are inlined under those dialects.
    let mergeable = !legacy_refs || obj.keys().all(|k| k == "$ref");
    let target = if in_nested_resource || !mergeable {
        None
    } else {
        obj.get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/$defs/"))
            // Multi-token pointers target something inside a def, and escapes
            // could make the raw suffix collide with an unrelated def name;
            // only plain single-token names are inlined.
            .filter(|name| !name.contains(['/', '~', '%']))
            .and_then(|name| inlinable.get(name))
            .cloned()
    };
    if let Some(Value::Object(target)) = target {
        let conflict = obj.iter().any(|(k, v)| {
            k != "$ref" && k != "description" && target.get(k).is_some_and(|tv| tv != v)
        });
        if !conflict {
            obj.remove("$ref");
            for (k, v) in &target {
                if k != "description" && !obj.contains_key(k) {
                    obj.insert(k.clone(), v.clone());
                }
            }
            if let Some(inner) = target.get("description").and_then(Value::as_str) {
                let merged = match obj.get("description").and_then(Value::as_str) {
                    Some(outer) => format!("{outer}. {inner}"),
                    None => inner.to_owned(),
                };
                obj.insert("description".to_owned(), Value::String(merged));
            }
            *changed = true;
            return;
        }
    }
    for_each_subschema_mut(obj, &mut |child| {
        inline_refs_scoped(
            child,
            inlinable,
            legacy_refs,
            changed,
            false,
            in_nested_resource,
        );
    });
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

fn insert_def_ref(key: &str, value: &Value, used: &mut HashSet<String>) {
    // `$dynamicRef`/`$recursiveRef` with a pointer fragment resolve like
    // `$ref` when the target carries no matching anchor.
    if !matches!(key, "$ref" | "$dynamicRef" | "$recursiveRef") {
        return;
    }
    let Some(raw) = value.as_str() else {
        return;
    };
    // The first pointer token names the def that must stay alive. Split
    // at the literal `#` before percent-decoding (a decoded `%23` in the
    // base URI is not a fragment delimiter), accept any base URI before
    // the fragment (absolute self-references), check the verbatim and
    // decoded fragment forms, and record tokens both raw and
    // JSON-Pointer-unescaped: extra entries only ever retain more defs,
    // never prune live ones.
    let fragment = match raw.split_once('#') {
        Some((_, fragment)) => format!("#{fragment}"),
        None => raw.to_owned(),
    };
    for form in [percent_decode(&fragment), fragment] {
        if let Some(first) = form
            .strip_prefix("#/$defs/")
            .and_then(|pointer| pointer.split('/').next())
        {
            used.insert(first.to_owned());
            used.insert(first.replace("~1", "/").replace("~0", "~"));
        }
    }
}

fn add_refs(node: &Value, used: &mut HashSet<String>) {
    match node {
        Value::Object(obj) => {
            for (k, v) in obj {
                insert_def_ref(k, v, used);
                add_refs(v, used);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                add_refs(v, used);
            }
        }
        _ => {}
    }
}

/// Defs reachable from outside `$defs`, followed transitively through kept
/// defs — a def referenced only by another live def must survive the prune.
fn collect_used_defs(schema: &Value) -> HashSet<String> {
    let mut used = HashSet::new();
    if let Some(obj) = schema.as_object() {
        for (k, v) in obj {
            insert_def_ref(k, v, &mut used);
            if k != "$defs" {
                add_refs(v, &mut used);
            }
        }
    }

    if let Some(defs) = schema.get("$defs").and_then(Value::as_object) {
        // Anchor/`$id` based references resolve without a `#/$defs/` pointer,
        // so identity-bearing defs are never safe to prune.
        for (name, def) in defs {
            if contains_identity_keyword(def) {
                used.insert(name.clone());
            }
        }
        let mut queue: Vec<String> = used.iter().cloned().collect();
        while let Some(name) = queue.pop() {
            if let Some(def) = defs.get(&name) {
                let mut inner = HashSet::new();
                add_refs(def, &mut inner);
                for n in inner {
                    if used.insert(n.clone()) {
                        queue.push(n);
                    }
                }
            }
        }
    }
    used
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn collapses_ref_oneof_of_consts_into_enum_and_shrinks_payload() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "CacheCommand": {
                    "description": "Enum for command",
                    "oneOf": [
                        {"description": "List all cached entries", "type": "string", "const": "list"},
                        {"description": "Clear all cached entries", "type": "string", "const": "clear"},
                        {"description": "Inspect cache statistics", "type": "string", "const": "stats"},
                        {"description": "Prune expired entries", "type": "string", "const": "prune"}
                    ]
                }
            },
            "properties": {
                "command": {"description": "The command", "$ref": "#/$defs/CacheCommand"}
            },
            "required": ["command"]
        });
        let before_len = serde_json::to_string(&schema).expect("before").len();

        assert!(collapse_const_unions(&mut schema));
        let after_len = serde_json::to_string(&schema).expect("after").len();
        assert!(
            after_len < before_len,
            "expected collapsed schema ({after_len} B) to be smaller than original ({before_len} B)"
        );

        assert!(schema.get("$defs").is_none(), "$defs should be inlined");
        let command = &schema["properties"]["command"];
        assert_eq!(command["type"], "string");
        assert_eq!(command["enum"], json!(["list", "clear", "stats", "prune"]));
        let desc = command["description"].as_str().expect("merged description");
        assert!(desc.contains("The command"));
        assert!(desc.contains("list: List all cached entries"));
        assert!(desc.contains("clear: Clear all cached entries"));
    }

    #[test]
    fn collapses_inline_anyof_of_consts() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "mode": {
                    "anyOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                }
            }
        });

        assert!(normalize_input_schema(&mut schema));
        assert_eq!(schema["properties"]["mode"]["type"], "string");
        assert_eq!(schema["properties"]["mode"]["enum"], json!(["a", "b"]));
    }

    #[test]
    fn leaves_nullable_enum_ref_and_data_carrying_unions_untouched() {
        let mut nullable = json!({
            "type": "object",
            "$defs": {
                "Align": {"type": "string", "enum": ["left", "right"]}
            },
            "properties": {
                "alignment": {
                    "description": "Text alignment",
                    "anyOf": [
                        {"$ref": "#/$defs/Align"},
                        {"type": "null"}
                    ]
                }
            }
        });
        collapse_const_unions(&mut nullable);
        let align = &nullable["properties"]["alignment"];
        assert!(align.get("anyOf").is_some(), "nullable anyOf preserved");
        assert!(align.get("enum").is_none(), "must not flatten to enum");

        let mut data_union = json!({
            "type": "object",
            "properties": {
                "value": {
                    "anyOf": [
                        {"type": "number"},
                        {"type": "object", "properties": {"label": {"type": "string"}}}
                    ]
                }
            }
        });
        let before = data_union.clone();
        collapse_const_unions(&mut data_union);
        assert_eq!(data_union, before);
    }

    #[test]
    fn keeps_defs_referenced_only_from_other_kept_defs() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast", "description": "Fast"},
                        {"type": "string", "const": "slow", "description": "Slow"}
                    ]
                },
                "Outer": {
                    "type": "object",
                    "properties": {"inner": {"$ref": "#/$defs/Inner"}}
                },
                "Inner": {
                    "type": "object",
                    "properties": {"x": {"type": "number"}}
                },
                "Dead": {
                    "type": "string",
                    "enum": ["unused"]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "outer": {"$ref": "#/$defs/Outer"}
            },
            "required": ["mode", "outer"]
        });

        assert!(collapse_const_unions(&mut schema));
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["fast", "slow"])
        );
        assert_eq!(schema["properties"]["outer"]["$ref"], "#/$defs/Outer");
        assert!(schema["$defs"]["Inner"].is_object());
        assert!(schema["$defs"].get("Mode").is_none());
        assert!(schema["$defs"].get("Dead").is_none());
    }

    #[test]
    fn respects_sibling_constraints_and_duplicate_consts() {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "locked": {
                    "enum": ["a"],
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                },
                "double": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ],
                    "anyOf": [
                        {"type": "string", "const": "b"},
                        {"type": "string", "const": "c"}
                    ]
                },
                "dupOne": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "a"}
                    ]
                },
                "dupAny": {
                    "anyOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                }
            }
        });
        let locked_before = schema["properties"]["locked"].clone();
        let dup_one_before = schema["properties"]["dupOne"].clone();
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(schema["properties"]["locked"], locked_before);
        assert_eq!(schema["properties"]["double"]["enum"], json!(["a", "b"]));
        assert!(schema["properties"]["double"].get("anyOf").is_some());
        assert_eq!(schema["properties"]["dupOne"], dup_one_before);
        assert_eq!(schema["properties"]["dupAny"]["enum"], json!(["a", "b"]));
    }

    #[test]
    fn preserves_ref_siblings_when_inlining_and_keeps_conflicts() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "safe"},
                        {"type": "string", "const": "fast"}
                    ]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode", "default": "safe", "description": "The mode"},
                "locked": {"$ref": "#/$defs/Mode", "enum": ["safe"]}
            }
        });
        assert!(collapse_const_unions(&mut schema));
        let mode = &schema["properties"]["mode"];
        assert_eq!(mode["default"], "safe");
        assert_eq!(mode["enum"], json!(["safe", "fast"]));
        assert!(mode.get("$ref").is_none());
        let locked = &schema["properties"]["locked"];
        assert_eq!(locked["$ref"], "#/$defs/Mode");
        assert_eq!(locked["enum"], json!(["safe"]));
        assert_eq!(schema["$defs"]["Mode"]["enum"], json!(["safe", "fast"]));
    }

    #[test]
    fn keeps_defs_for_exotic_reference_forms_and_skips_multi_token_inline() {
        let mut schema = json!({
            "$id": "https://example.com/tool",
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                },
                "Nested": {
                    "type": "object",
                    "properties": {"value": {"type": "string"}}
                },
                "A/properties/value": {"type": "string", "enum": ["collide"]},
                "Mode Name": {"type": "object"},
                "Encoded": {"type": "object"},
                "Dynamic": {"type": "object"},
                "Legacy": {"type": "object"},
                "Absolute": {"type": "object"},
                "Tricky": {"type": "object"}
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "value": {"$ref": "#/$defs/Nested/properties/value"},
                "collide": {"$ref": "#/$defs/A/properties/value"},
                "name": {"$ref": "#/$defs/Mode%20Name"},
                "encoded": {"$ref": "#/%24defs/Encoded"},
                "dynamic": {"$dynamicRef": "#/$defs/Dynamic"},
                "legacy": {"$recursiveRef": "#/$defs/Legacy"},
                "absolute": {"$ref": "https://example.com/tool#/$defs/Absolute"},
                "tricky": {"$ref": "https://example.com/tool%23x#/%24defs/Tricky"}
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert!(schema["$defs"].get("Mode").is_none());
        assert_eq!(
            schema["properties"]["collide"]["$ref"],
            "#/$defs/A/properties/value"
        );
        for def in [
            "Nested",
            "Mode Name",
            "Encoded",
            "Dynamic",
            "Legacy",
            "Absolute",
            "Tricky",
        ] {
            assert!(schema["$defs"][def].is_object(), "{def} must survive");
        }
    }

    #[test]
    fn keeps_identity_bearing_and_dialect_redeclaring_defs() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Anchored": {"$anchor": "anchored", "type": "string", "enum": ["x", "y"]},
                "NestedAnchor": {
                    "type": "string",
                    "enum": ["x", "y"],
                    "allOf": [{"$anchor": "mode"}]
                },
                "Draft04": {
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "type": "string",
                    "enum": ["safe", "fast"]
                },
                "Plain": {
                    "oneOf": [
                        {"type": "string", "const": "a"},
                        {"type": "string", "const": "b"}
                    ]
                }
            },
            "properties": {
                "anchored": {"$ref": "#anchored"},
                "nested": {"$ref": "#/$defs/NestedAnchor"},
                "draft04": {"$ref": "#/$defs/Draft04", "const": "safe"},
                "plain": {"$ref": "#/$defs/Plain"}
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(schema["properties"]["anchored"]["$ref"], "#anchored");
        assert_eq!(
            schema["properties"]["nested"]["$ref"],
            "#/$defs/NestedAnchor"
        );
        assert_eq!(schema["properties"]["draft04"]["$ref"], "#/$defs/Draft04");
        assert!(schema["$defs"]["Anchored"].is_object());
        assert!(schema["$defs"]["NestedAnchor"].is_object());
        assert!(schema["$defs"]["Draft04"].is_object());
        assert_eq!(schema["properties"]["plain"]["enum"], json!(["a", "b"]));
    }

    #[test]
    fn skips_inlining_inside_nested_id_resources() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "embedded": {
                    "$id": "https://example.com/embedded",
                    "$defs": {"Mode": {"type": "string", "enum": ["other"]}},
                    "properties": {"inner": {"$ref": "#/$defs/Mode"}}
                }
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["fast", "slow"])
        );
        assert_eq!(
            schema["properties"]["embedded"]["properties"]["inner"]["$ref"],
            "#/$defs/Mode"
        );
    }

    #[test]
    fn leaves_instance_data_untouched() {
        let mut schema = json!({
            "type": "object",
            "$defs": {
                "Mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                }
            },
            "properties": {
                "mode": {"$ref": "#/$defs/Mode"},
                "config": {
                    "type": "object",
                    "default": {"$ref": "#/$defs/Mode"},
                    "examples": [{"oneOf": [{"type": "string", "const": "fast"}]}],
                    "const": {"oneOf": [{"type": "string", "const": "fast"}]},
                    "enum": [{"oneOf": [{"type": "string", "const": "fast"}]}]
                }
            }
        });
        assert!(collapse_const_unions(&mut schema));
        assert_eq!(
            schema["properties"]["mode"],
            json!({"type": "string", "enum": ["fast", "slow"]})
        );
        assert_eq!(
            schema["properties"]["config"]["default"],
            json!({"$ref": "#/$defs/Mode"})
        );
        assert_eq!(
            schema["properties"]["config"]["examples"],
            json!([{"oneOf": [{"type": "string", "const": "fast"}]}])
        );
        assert_eq!(
            schema["properties"]["config"]["const"],
            json!({"oneOf": [{"type": "string", "const": "fast"}]})
        );
        assert_eq!(
            schema["properties"]["config"]["enum"],
            json!([{"oneOf": [{"type": "string", "const": "fast"}]}])
        );
    }

    #[test]
    fn leaves_declared_draft00_to_04_and_embedded_legacy_untouched() {
        for dialect in [
            "http://json-schema.org/draft-00/schema#",
            "http://json-schema.org/draft-01/schema#",
            "http://json-schema.org/draft-02/schema#",
            "http://json-schema.org/draft-03/schema#",
            "http://json-schema.org/draft-04/schema#",
        ] {
            let mut schema = json!({
                "$schema": dialect,
                "type": "object",
                "properties": {
                    "mode": {
                        "oneOf": [
                            {"type": "string", "const": "fast"},
                            {"type": "string", "const": "slow"}
                        ]
                    }
                }
            });
            let before = schema.clone();
            assert!(!collapse_const_unions(&mut schema), "dialect {dialect}");
            assert_eq!(schema, before);
        }

        let mut mixed = json!({
            "type": "object",
            "properties": {
                "mode": {
                    "oneOf": [
                        {"type": "string", "const": "fast"},
                        {"type": "string", "const": "slow"}
                    ]
                },
                "embedded": {
                    "$id": "https://example.com/legacy",
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "properties": {
                        "inner": {
                            "oneOf": [
                                {"type": "string", "const": "a"},
                                {"type": "string", "const": "b"}
                            ]
                        }
                    }
                }
            }
        });
        let embedded_before = mixed["properties"]["embedded"].clone();
        assert!(collapse_const_unions(&mut mixed));
        assert_eq!(mixed["properties"]["mode"]["enum"], json!(["fast", "slow"]));
        assert_eq!(mixed["properties"]["embedded"], embedded_before);
    }

    #[test]
    fn skips_sibling_merge_under_draft06_and_draft07() {
        for dialect in [
            "http://json-schema.org/draft-06/schema#",
            "http://json-schema.org/draft-07/schema#",
        ] {
            let mut schema = json!({
                "$schema": dialect,
                "type": "object",
                "$defs": {
                    "Mode": {
                        "oneOf": [
                            {"type": "string", "const": "safe"},
                            {"type": "string", "const": "fast"}
                        ]
                    }
                },
                "properties": {
                    "mode": {"$ref": "#/$defs/Mode", "const": "safe"},
                    "documented": {"$ref": "#/$defs/Mode", "description": "ignored"},
                    "bare": {"$ref": "#/$defs/Mode"}
                }
            });
            assert!(collapse_const_unions(&mut schema), "dialect {dialect}");
            for prop in ["mode", "documented"] {
                let node = &schema["properties"][prop];
                assert_eq!(node["$ref"], "#/$defs/Mode");
                assert!(node.get("enum").is_none());
            }
            assert_eq!(
                schema["properties"]["bare"]["enum"],
                json!(["safe", "fast"])
            );
            assert!(schema["$defs"]["Mode"].is_object());
        }
    }

    #[test]
    fn reports_change_when_pruning_unused_defs_and_skips_plain_schema() {
        let mut with_unused = json!({
            "type": "object",
            "$defs": {
                "Unused": {"type": "string", "enum": ["a"]},
                "Kept": {"type": "object", "properties": {"x": {"type": "number"}}}
            },
            "properties": {"kept": {"$ref": "#/$defs/Kept"}}
        });
        assert!(collapse_const_unions(&mut with_unused));
        assert!(with_unused["$defs"].get("Unused").is_none());
        assert!(with_unused["$defs"]["Kept"].is_object());

        let mut plain = json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"]
        });
        let before = plain.clone();
        assert!(!collapse_const_unions(&mut plain));
        assert_eq!(plain, before);

        let mut non_object = json!("not-an-object");
        assert!(!normalize_input_schema(&mut non_object));
    }
}

//! Permission rule normalization and V1 tool/permission migration.

use serde_json::{Map, Value};

use super::copy::jp;
use super::ctx::Ctx;

// ---------------------------------------------------------------------------
// Permissions and policies

pub(super) fn normalize_permissions(
    input: &Map<String, Value>,
    out: &mut Map<String, Value>,
    ctx: &mut Ctx,
) {
    let mut rules = Vec::new();
    if let Some(value) = input.get("tools") {
        let (tool_rules, tool_cfg) = normalize_root_tools(value, ctx);
        rules.extend(tool_rules);
        if !tool_cfg.is_empty() {
            out.insert("tools".to_owned(), Value::Object(tool_cfg));
        }
    }
    if let Some(value) = input.get("permission") {
        rules.extend(migrate_permission_v1(value, ctx, "$.permission"));
    }
    if let Some(value) = input.get("permissions") {
        rules.extend(normalize_rules(value, ctx, "$.permissions"));
    }
    if !rules.is_empty() || input.get("permissions").is_some_and(Value::is_array) {
        out.insert("permissions".to_owned(), Value::Array(rules));
    }
}

fn normalize_root_tools(value: &Value, ctx: &mut Ctx) -> (Vec<Value>, Map<String, Value>) {
    let Some(entries) = value.as_object() else {
        ctx.invalid("$.tools");
        return (Vec::new(), Map::new());
    };
    let mut rules = Vec::new();
    let mut settings = Map::new();
    for (key, val) in entries {
        let path = jp("$.tools", key);
        match key.as_str() {
            "sandbox" => match val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                Some(mode) => {
                    settings.insert("sandbox".to_owned(), Value::String(mode.to_owned()));
                }
                None => ctx.invalid(&path),
            },
            "writable_paths" => match val.as_array() {
                Some(items) => {
                    let mut paths = Vec::new();
                    for (idx, item) in items.iter().enumerate() {
                        match item.as_str() {
                            Some(p) => paths.push(Value::String(p.to_owned())),
                            None => ctx.invalid(&jp(&path, &idx.to_string())),
                        }
                    }
                    settings.insert("writable_paths".to_owned(), Value::Array(paths));
                }
                None => ctx.invalid(&path),
            },
            "scrub_secrets" => match val.as_bool() {
                Some(flag) => {
                    settings.insert("scrub_secrets".to_owned(), Value::Bool(flag));
                }
                None => ctx.invalid(&path),
            },
            _ => match val.as_bool() {
                Some(enabled) => rules.push(rule(
                    &normalize_action(key),
                    "*",
                    if enabled { "allow" } else { "deny" },
                )),
                None => ctx.invalid(&path),
            },
        }
    }
    (rules, settings)
}

pub(super) fn migrate_tools(value: &Value, ctx: &mut Ctx, base: &str) -> Vec<Value> {
    let Some(entries) = value.as_object() else {
        ctx.invalid(base);
        return Vec::new();
    };
    let mut rules = Vec::new();
    for (action, enabled) in entries {
        let path = jp(base, action);
        match enabled.as_bool() {
            Some(enabled) => rules.push(rule(
                &normalize_action(action),
                "*",
                if enabled { "allow" } else { "deny" },
            )),
            None => ctx.invalid(&path),
        }
    }
    rules
}

pub(super) fn migrate_permission_v1(value: &Value, ctx: &mut Ctx, base: &str) -> Vec<Value> {
    let mut rules = Vec::new();
    if let Some(effect) = value.as_str() {
        match crate::permissions::Effect::parse(effect) {
            Some(effect) => rules.push(rule("*", "*", effect.as_str())),
            None => ctx.invalid(base),
        }
        return rules;
    }
    let Some(entries) = value.as_object() else {
        ctx.invalid(base);
        return rules;
    };
    for (action, value) in entries {
        let path = jp(base, action);
        if let Some(effect) = value.as_str() {
            match crate::permissions::Effect::parse(effect) {
                Some(effect) => rules.push(rule(&normalize_action(action), "*", effect.as_str())),
                None => ctx.invalid(&path),
            }
            continue;
        }
        let Some(resources) = value.as_object() else {
            ctx.invalid(&path);
            continue;
        };
        for (resource, effect) in resources {
            match effect.as_str().and_then(crate::permissions::Effect::parse) {
                Some(effect) => {
                    rules.push(rule(&normalize_action(action), resource, effect.as_str()));
                }
                None => ctx.invalid(&jp(&path, resource)),
            }
        }
    }
    rules
}

pub(super) fn normalize_rules(value: &Value, ctx: &mut Ctx, base: &str) -> Vec<Value> {
    let Some(rules) = value.as_array() else {
        ctx.invalid(base);
        return Vec::new();
    };
    let mut result = Vec::new();
    for (index, item) in rules.iter().enumerate() {
        let path = jp(base, &index.to_string());
        let Some(object) = item.as_object() else {
            ctx.invalid(&path);
            continue;
        };
        let action = object.get("action").and_then(Value::as_str);
        let resource = object.get("resource").and_then(Value::as_str);
        let effect = object
            .get("effect")
            .and_then(Value::as_str)
            .and_then(crate::permissions::Effect::parse);
        match (action, resource, effect) {
            (Some(action), Some(resource), Some(effect)) => {
                result.push(rule(&normalize_action(action), resource, effect.as_str()));
            }
            _ => ctx.invalid(&path),
        }
    }
    result
}

pub(super) fn rule(action: &str, resource: &str, effect: &str) -> Value {
    serde_json::json!({
        "action": action,
        "resource": resource,
        "effect": effect,
    })
}

pub(super) fn normalize_action(action: &str) -> String {
    match action {
        "write" | "patch" | "apply_patch" | "symbol_edit" => "edit".to_owned(),
        "task" => "subagent".to_owned(),
        "bash" => "shell".to_owned(),
        "code_map" => "code_intel".to_owned(),
        other => other.to_owned(),
    }
}

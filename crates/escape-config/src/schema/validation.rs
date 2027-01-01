use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{ConfigEntry, EntryKind};

/// Current Escape Agent config schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Canonical `$schema` identifier written into `escape.jsonc`.
pub const SCHEMA_URL: &str = "https://escape-agent.dev/schema/config-v1.json";

/// Schema section metadata for grouping settings in clients and UIs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSectionSchema {
    pub id: String,
    pub label: String,
    pub description: String,
    pub order: u32,
}

/// Allowed control / value kind for a schema field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Bool,
    Integer,
    Number,
    String,
    Enum,
    Model,
    StringArray,
    Rules,
    Json,
}

/// Metadata for a single configurable setting key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFieldSchema {
    pub path: String,
    pub section: String,
    pub label: String,
    pub description: String,
    pub kind: FieldKind,
    pub default: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    pub hot_reload: bool,
    pub restart_required: bool,
}

/// Complete schema payload returned by `GET /api/config/schema`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSchema {
    pub version: u32,
    pub schema_url: String,
    pub reload_mode: String,
    pub sections: Vec<ConfigSectionSchema>,
    pub fields: Vec<ConfigFieldSchema>,
}

/// Structured validation error tied to a dotted config path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

impl ValidationIssue {
    #[must_use]
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

fn sec(id: &str, label: &str, description: &str, order: u32) -> ConfigSectionSchema {
    ConfigSectionSchema {
        id: id.to_owned(),
        label: label.to_owned(),
        description: description.to_owned(),
        order,
    }
}

#[allow(clippy::too_many_arguments)]
fn field(
    path: &str,
    section: &str,
    label: &str,
    description: &str,
    kind: FieldKind,
    default: Value,
    min: Option<f64>,
    max: Option<f64>,
    options: Option<&[&str]>,
    nullable: bool,
) -> ConfigFieldSchema {
    ConfigFieldSchema {
        path: path.to_owned(),
        section: section.to_owned(),
        label: label.to_owned(),
        description: description.to_owned(),
        kind,
        default,
        min,
        max,
        options: options.map(|opts| opts.iter().map(|s| (*s).to_owned()).collect()),
        nullable: nullable.then_some(true),
        hot_reload: true,
        restart_required: false,
    }
}

/// Build the authoritative Escape Agent configuration schema.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn schema() -> ConfigSchema {
    let sections = schema_sections();
    let mut fields = schema_core_fields();
    fields.extend(schema_runtime_fields());
    ConfigSchema {
        version: SCHEMA_VERSION,
        schema_url: SCHEMA_URL.to_owned(),
        reload_mode: "hot".to_owned(),
        sections,
        fields,
    }
}

/// Deep-merge `patch` into `target` in place.
///
/// - Objects merge recursively key-by-key.
/// - `Value::Null` removes the key from the target object.
/// - Arrays and scalars replace the previous value wholesale.
pub fn deep_merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(t_map), Value::Object(p_map)) => {
            for (k, v) in p_map {
                if v.is_null() {
                    t_map.remove(k);
                } else if let Some(existing) = t_map.get_mut(k) {
                    if existing.is_object() && v.is_object() {
                        deep_merge(existing, v);
                    } else {
                        *existing = v.clone();
                    }
                } else {
                    t_map.insert(k.clone(), v.clone());
                }
            }
        }
        (t_val, p_val) => *t_val = p_val.clone(),
    }
}

/// Look up a dotted path (e.g. `"tools.search.include_gitignored"`).
#[must_use]
pub fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for part in path.split('.') {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

/// Remove a dotted path from a JSON object, pruning empty intermediate objects.
pub fn remove_path(root: &mut Map<String, Value>, path: &str) -> bool {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return false;
    }
    remove_parts(root, &parts)
}

fn remove_parts(map: &mut Map<String, Value>, parts: &[&str]) -> bool {
    if parts.len() == 1 {
        return map.remove(parts[0]).is_some();
    }
    let Some(Value::Object(child)) = map.get_mut(parts[0]) else {
        return false;
    };
    let removed = remove_parts(child, &parts[1..]);
    if child.is_empty() {
        map.remove(parts[0]);
    }
    removed
}

/// Validate a config patch object against the known schema fields.
#[must_use]
pub fn validate_patch(patch: &Value) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let Some(root) = patch.as_object() else {
        issues.push(ValidationIssue::new(
            "$",
            "config patch must be a JSON object",
        ));
        return issues;
    };
    let def = schema();
    for field in &def.fields {
        let Some(value) = get_path(patch, &field.path) else {
            continue;
        };
        if value.is_null() {
            // `null` clears a key back to its default in PATCH semantics.
            continue;
        }
        if field.path == "mcp.timeout" && value.is_object() {
            validate_mcp_timeout_object(value, &mut issues);
            continue;
        }
        validate_field_value(field, value, &mut issues);
    }
    // Validate `permissions` object form if supplied.
    if let Some(Value::Object(perms)) = root.get("permissions") {
        if let Some(def_eff) = perms.get("default_effect")
            && !def_eff.is_null()
            && def_eff
                .as_str()
                .and_then(crate::permissions::Effect::parse)
                .is_none()
        {
            issues.push(ValidationIssue::new(
                "permissions.default_effect",
                "expected one of: allow, ask, deny",
            ));
        }
        if let Some(policy) = perms.get("shell_search_policy")
            && !policy.is_null()
            && policy
                .as_str()
                .and_then(crate::permissions::ShellSearchPolicy::parse)
                .is_none()
        {
            issues.push(ValidationIssue::new(
                "permissions.shell_search_policy",
                "expected one of: allow, deny_readonly, deny_all",
            ));
        }
        if let Some(rules) = perms.get("rules")
            && !rules.is_null()
        {
            validate_rules(rules, "permissions.rules", &mut issues);
        }
    }
    issues
}

fn validate_mcp_timeout_object(value: &Value, issues: &mut Vec<ValidationIssue>) {
    let Some(obj) = value.as_object() else {
        issues.push(ValidationIssue::new(
            "mcp.timeout",
            "expected a positive integer or { startup?, catalog?, execution? } object",
        ));
        return;
    };
    for (key, val) in obj {
        if val.is_null() {
            continue;
        }
        if !matches!(key.as_str(), "startup" | "catalog" | "execution") {
            issues.push(ValidationIssue::new(
                format!("mcp.timeout.{key}"),
                "expected one of: startup, catalog, execution",
            ));
            continue;
        }
        if val.as_u64().is_none_or(|n| n == 0) {
            issues.push(ValidationIssue::new(
                format!("mcp.timeout.{key}"),
                "expected a positive integer",
            ));
        }
    }
}

fn validate_field_value(
    field: &ConfigFieldSchema,
    value: &Value,
    issues: &mut Vec<ValidationIssue>,
) {
    match field.kind {
        FieldKind::Bool => {
            if !value.is_boolean() {
                issues.push(ValidationIssue::new(&field.path, "expected a boolean"));
            }
        }
        FieldKind::Integer => {
            #[allow(clippy::cast_precision_loss)]
            let Some(num) = value
                .as_i64()
                .map(|n| n as f64)
                .or_else(|| value.as_u64().map(|n| n as f64))
            else {
                issues.push(ValidationIssue::new(&field.path, "expected an integer"));
                return;
            };
            check_bounds(field, num, issues);
        }
        FieldKind::Number => {
            let Some(num) = value.as_f64() else {
                issues.push(ValidationIssue::new(&field.path, "expected a number"));
                return;
            };
            check_bounds(field, num, issues);
        }
        FieldKind::String => {
            if !value.is_string() {
                issues.push(ValidationIssue::new(&field.path, "expected a string"));
            }
        }
        FieldKind::Model => {
            let valid_str = value.as_str().is_some_and(|s| !s.trim().is_empty());
            let valid_obj = value.as_object().is_some_and(|obj| {
                obj.get("providerID")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                    && obj
                        .get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    && obj
                        .get("variant")
                        .is_none_or(|v| v.is_null() || v.as_str().is_some())
            });
            if !valid_str && !valid_obj {
                issues.push(ValidationIssue::new(
                    &field.path,
                    "expected a model ref string or { providerID, model, variant? } object",
                ));
            }
        }
        FieldKind::Enum => {
            let Some(text) = value.as_str() else {
                issues.push(ValidationIssue::new(
                    &field.path,
                    "expected a string enum value",
                ));
                return;
            };
            if let Some(options) = &field.options
                && !options.iter().any(|opt| opt == text)
            {
                issues.push(ValidationIssue::new(
                    &field.path,
                    format!("expected one of: {}", options.join(", ")),
                ));
            }
        }
        FieldKind::StringArray => {
            if !value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
            {
                issues.push(ValidationIssue::new(
                    &field.path,
                    "expected an array of strings",
                ));
            }
        }
        FieldKind::Rules => {
            validate_rules(value, &field.path, issues);
        }
        FieldKind::Json => {
            if !value.is_object() {
                issues.push(ValidationIssue::new(&field.path, "expected a JSON object"));
            }
        }
    }
}

fn check_bounds(field: &ConfigFieldSchema, num: f64, issues: &mut Vec<ValidationIssue>) {
    if let Some(min) = field.min
        && num < min
    {
        issues.push(ValidationIssue::new(
            &field.path,
            format!("value must be >= {min}"),
        ));
    }
    if let Some(max) = field.max
        && num > max
    {
        issues.push(ValidationIssue::new(
            &field.path,
            format!("value must be <= {max}"),
        ));
    }
}

fn validate_rules(value: &Value, path: &str, issues: &mut Vec<ValidationIssue>) {
    let Some(items) = value.as_array() else {
        issues.push(ValidationIssue::new(
            path,
            "expected an array of permission rules",
        ));
        return;
    };
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}]"),
                "rule must be an object with action, resource, effect",
            ));
            continue;
        };
        if obj
            .get("action")
            .is_none_or(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
        {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}].action"),
                "non-empty string required",
            ));
        }
        if obj
            .get("resource")
            .is_none_or(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
        {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}].resource"),
                "non-empty string required",
            ));
        }
        if obj
            .get("effect")
            .and_then(Value::as_str)
            .and_then(crate::permissions::Effect::parse)
            .is_none()
        {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}].effect"),
                "expected one of: allow, ask, deny",
            ));
        }
    }
}

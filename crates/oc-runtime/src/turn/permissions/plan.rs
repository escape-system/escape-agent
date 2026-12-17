use oc_config::Effect as ConfigEffect;
use serde_json::{Map, Value};

use crate::runtime::Runtime;
use crate::turn::types::PendingToolCall;

use super::actions::normalize_tool_name;
use super::target::{
    canonical_target_and_external, first_trimmed, permission_target, trimmed_field,
};

/// Whether any resource-scoped `allow` rule keeps `action` visible for the
/// computed tool list (for example organizer `job status`/`job wait`). Actual
/// authorization still enforces each resource scope.
pub(in crate::turn) fn has_resource_scoped_allow(
    runtime: &Runtime,
    agent_id: &str,
    session_rules: &[oc_config::PermissionRule],
    action: &str,
) -> bool {
    let mut rules: Vec<(String, String, ConfigEffect)> = Vec::new();
    if let Some(agent) = runtime.inner.config.config.agent(agent_id)
        && let Some(items) = agent.get("permissions").and_then(Value::as_array)
    {
        for item in items {
            let Some(rule_action) = item.get("action").and_then(Value::as_str) else {
                continue;
            };
            let Some(rule_resource) = item.get("resource").and_then(Value::as_str) else {
                continue;
            };
            let effect = match item.get("effect").and_then(Value::as_str) {
                Some("allow") => ConfigEffect::Allow,
                Some("deny") => ConfigEffect::Deny,
                _ => ConfigEffect::Ask,
            };
            rules.push((rule_action.to_owned(), rule_resource.to_owned(), effect));
        }
    }
    for rule in session_rules {
        rules.push((rule.action.clone(), rule.resource.clone(), rule.effect));
    }
    for (index, (rule_action, rule_resource, effect)) in rules.iter().enumerate() {
        if *effect != ConfigEffect::Allow || rule_resource == "*" {
            continue;
        }
        if !oc_config::wildcard_match(
            normalize_permission_action(action),
            normalize_permission_action(rule_action),
        ) {
            continue;
        }
        let shadowed =
            rules[index + 1..]
                .iter()
                .any(|(later_action, later_resource, later_effect)| {
                    *later_effect == ConfigEffect::Deny
                        && oc_config::wildcard_match(
                            normalize_permission_action(action),
                            normalize_permission_action(later_action),
                        )
                        && oc_config::wildcard_match(rule_resource, later_resource)
                });
        if !shadowed {
            return true;
        }
    }
    false
}

fn normalize_permission_action(name: &str) -> &str {
    match name {
        "code_map" => "code_intel",
        "bash" => "shell",
        other => other,
    }
}

pub(super) struct PermissionCheckPlan {
    pub(super) external: Vec<String>,
    pub(super) checks: Vec<(String, String)>,
}

fn push_unique_str(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.contains(&item) {
        list.push(item);
    }
}

fn default_subagent_id(runtime: &Runtime) -> String {
    let merged = runtime.inner.config.config.merged();
    let raw = merged
        .pointer("/subagents/limits/default_agent")
        .or_else(|| merged.pointer("/subagents/default_agent"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("general");
    oc_config::normalize_agent_id(raw).to_owned()
}

pub(super) fn build_permission_plan(
    runtime: &Runtime,
    call: &PendingToolCall,
    directory: &str,
) -> PermissionCheckPlan {
    let tool = normalize_tool_name(&call.name);
    let input = &call.input;
    if tool == "patch" {
        let patch_text = input
            .get("patchText")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut external = Vec::new();
        let mut checks = Vec::new();
        for target in oc_tools::patch::patch_targets(patch_text) {
            let (path, ext) = canonical_target_and_external(directory, &target);
            if let Some(ext_path) = ext {
                push_unique_str(&mut external, ext_path);
            }
            checks.push(("edit".to_owned(), path));
        }
        return PermissionCheckPlan { external, checks };
    }
    if tool == "symbol_edit" {
        let input_val = Value::Object(input.clone());
        let action = if crate::snapshot::is_symbol_edit_preview(&input_val) {
            "read"
        } else {
            "edit"
        };
        let mut targets = crate::snapshot::symbol_edit_target_paths(&input_val);
        if targets.is_empty() {
            targets.push(directory.to_owned());
        }
        let mut external = Vec::new();
        let mut checks = Vec::new();
        for raw in targets {
            let (path, ext) = canonical_target_and_external(directory, &raw);
            if let Some(ext_path) = ext {
                push_unique_str(&mut external, ext_path);
            }
            checks.push((action.to_owned(), path));
        }
        return PermissionCheckPlan { external, checks };
    }
    if tool == "code_intel" {
        return code_intel_permission_plan(input, directory);
    }
    if matches!(tool, "job" | "lane") {
        return job_permission_plan(input, directory);
    }
    if tool == "skill_lint" {
        let id = trimmed_field(input, "id").unwrap_or("*");
        let mut checks = vec![("skill".to_owned(), id.to_owned())];
        let mut external = Vec::new();
        if let Some(raw_path) = trimmed_field(input, "path") {
            let (path, ext) = canonical_target_and_external(directory, raw_path);
            if let Some(ext_path) = ext {
                push_unique_str(&mut external, ext_path);
            }
            checks.push(("read".to_owned(), path));
        }
        return PermissionCheckPlan { external, checks };
    }
    if tool == "box_meta" {
        let key = trimmed_field(input, "key").unwrap_or("*");
        let mut checks = vec![("box:write".to_owned(), key.to_owned())];
        if let Some(new_key) = trimmed_field(input, "new_key")
            && new_key != key
        {
            checks.push(("box:write".to_owned(), new_key.to_owned()));
        }
        return PermissionCheckPlan {
            external: Vec::new(),
            checks,
        };
    }
    if tool == "subagent" {
        let agent = trimmed_field(input, "agent").map_or_else(
            || default_subagent_id(runtime),
            |a| oc_config::normalize_agent_id(a).to_owned(),
        );
        return PermissionCheckPlan {
            external: Vec::new(),
            checks: vec![("subagent".to_owned(), agent)],
        };
    }
    let (action, resource, external) = permission_target(tool, input, directory);
    PermissionCheckPlan {
        external: external.into_iter().collect(),
        checks: vec![(action, resource)],
    }
}

fn code_intel_permission_plan(input: &Map<String, Value>, directory: &str) -> PermissionCheckPlan {
    let mut external = Vec::new();
    let mut push_path = |raw: &str| {
        let (_, ext) = canonical_target_and_external(directory, raw);
        if let Some(ext_path) = ext {
            push_unique_str(&mut external, ext_path);
        }
    };
    if let Some(p) = trimmed_field(input, "path") {
        push_path(p);
    }
    for key in ["files", "paths"] {
        if let Some(arr) = input.get(key).and_then(Value::as_array) {
            for item in arr.iter().filter_map(Value::as_str) {
                let trimmed = item.trim();
                if !trimmed.is_empty() {
                    push_path(trimmed);
                }
            }
        }
    }
    if matches!(
        trimmed_field(input, "operation"),
        Some("cochange" | "exercises")
    ) && let Some(q) = trimmed_field(input, "query")
        && !q.starts_with('-')
    {
        push_path(q);
    }
    let resource = first_trimmed(input, &["path", "url", "query"]).unwrap_or("*");
    PermissionCheckPlan {
        external,
        checks: vec![("code_intel".to_owned(), resource.to_owned())],
    }
}

pub(super) fn job_permission_plan(
    input: &Map<String, Value>,
    directory: &str,
) -> PermissionCheckPlan {
    let mut external = Vec::new();
    if let Some(cwd) = trimmed_field(input, "cwd") {
        let (_, ext) = canonical_target_and_external(directory, cwd);
        if let Some(ext_path) = ext {
            push_unique_str(&mut external, ext_path);
        }
    }
    let action_name = trimmed_field(input, "action");
    let action_res = action_name.unwrap_or("*");
    let mut checks = vec![("job".to_owned(), action_res.to_owned())];
    if !matches!(action_res, "status" | "wait")
        && let Some(lane) = trimmed_field(input, "lane")
        && lane != action_res
    {
        checks.push(("job".to_owned(), lane.to_owned()));
    }
    if matches!(action_name, Some("queue" | "schedule" | "merge"))
        && let Some(cmd) = trimmed_field(input, "command")
    {
        checks.push(("shell".to_owned(), cmd.to_owned()));
    } else if action_name == Some("merge")
        && let Some(sep) = trimmed_field(input, "separator")
    {
        let non_trivial = sep
            .chars()
            .any(|c| !c.is_whitespace() && !matches!(c, '&' | '|' | ';'));
        if non_trivial {
            checks.push(("shell".to_owned(), format!("echo ok {sep} echo ok")));
        }
    }
    if action_name == Some("split")
        && let Some(cmds) = input.get("commands").and_then(Value::as_array)
    {
        for cmd in cmds.iter().filter_map(Value::as_str) {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() {
                checks.push(("shell".to_owned(), trimmed.to_owned()));
            }
        }
    }
    PermissionCheckPlan { external, checks }
}

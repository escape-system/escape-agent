use std::path::{Path, PathBuf};
use std::sync::Arc;

use oc_config::Effect as ConfigEffect;
use oc_types::MessageId;
use oc_types::message::StructuredError;
use serde_json::{Map, Value};

use crate::runtime::{CancelToken, PermissionAsk, PermissionDecision, Runtime};

use super::types::{AuthFailure, PendingToolCall, ResolvedTurn};

pub(super) async fn authorize_tool_call(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    message_id: &MessageId,
    call: &PendingToolCall,
    cancel: &Arc<CancelToken>,
) -> Result<(), AuthFailure> {
    let plan = build_permission_plan(runtime, call, &turn.directory);
    for path in plan.external {
        runtime
            .authorize(
                turn,
                message_id,
                &call.name,
                &call.id,
                "external_directory",
                &path,
                cancel,
            )
            .await?;
    }
    for (action, resource) in plan.checks {
        runtime
            .authorize(
                turn, message_id, &call.name, &call.id, &action, &resource, cancel,
            )
            .await?;
    }
    Ok(())
}

pub(super) fn is_auto_allowed(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    call: &PendingToolCall,
) -> bool {
    if call.name == "patch" {
        return false;
    }
    let plan = build_permission_plan(runtime, call, &turn.directory);
    for path in plan.external {
        if runtime.effect(
            &turn.agent_id,
            &turn.session_rules,
            "external_directory",
            &path,
        ) != ConfigEffect::Allow
        {
            return false;
        }
    }
    plan.checks.into_iter().all(|(action, resource)| {
        runtime.action_effect(turn, &action, &resource) == ConfigEffect::Allow
    })
}

fn stricter_effect(left: ConfigEffect, right: ConfigEffect) -> ConfigEffect {
    match (left, right) {
        (ConfigEffect::Deny, _) | (_, ConfigEffect::Deny) => ConfigEffect::Deny,
        (ConfigEffect::Ask, _) | (_, ConfigEffect::Ask) => ConfigEffect::Ask,
        _ => ConfigEffect::Allow,
    }
}

impl Runtime {
    pub(super) fn action_effect(
        &self,
        turn: &ResolvedTurn,
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let normalized_action = normalize_tool_name(action);
        if normalized_action != "shell" {
            return self.effect(
                &turn.agent_id,
                &turn.session_rules,
                normalized_action,
                resource,
            );
        }
        self.shell_action_effect(turn, resource, 0)
    }

    fn shell_action_effect(
        &self,
        turn: &ResolvedTurn,
        resource: &str,
        depth: usize,
    ) -> ConfigEffect {
        // Data-only heredoc bodies are not commands; evaluate the command skeleton.
        let normalized = crate::turn::verify::strip_inert_heredocs(resource);
        let resource = normalized.as_str();
        let mut effect = self.effect(&turn.agent_id, &turn.session_rules, "shell", resource);
        if depth >= 6 {
            return effect;
        }
        let mut prev_pipeline_ok = true;
        for segment in crate::turn::verify::split_shell_pipeline_segments(resource) {
            let trimmed = segment.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if segment.piped_from_prev
                && prev_pipeline_ok
                && crate::turn::verify::is_piped_stream_shaper(trimmed)
            {
                continue;
            }
            let mut seg_effect = self.effect(&turn.agent_id, &turn.session_rules, "shell", trimmed);
            let tokens = crate::turn::verify::tokenize_shell(trimmed);
            let start = crate::turn::verify::strip_command_wrappers(&tokens);
            if start < tokens.len() {
                let tail = &tokens[start..];
                if start > 0 {
                    let unwrapped = tail.join(" ");
                    seg_effect = stricter_effect(
                        seg_effect,
                        self.effect(&turn.agent_id, &turn.session_rules, "shell", &unwrapped),
                    );
                }
                if let Some(bin) = Path::new(&tail[0]).file_name().and_then(|n| n.to_str())
                    && bin != tail[0]
                {
                    let mut normalized = Vec::with_capacity(tail.len());
                    normalized.push(bin.to_owned());
                    normalized.extend(tail[1..].iter().cloned());
                    seg_effect = stricter_effect(
                        seg_effect,
                        self.effect(
                            &turn.agent_id,
                            &turn.session_rules,
                            "shell",
                            &normalized.join(" "),
                        ),
                    );
                }
            }
            for nested in crate::turn::verify::nested_shell_commands(trimmed) {
                seg_effect = stricter_effect(
                    seg_effect,
                    self.shell_action_effect(turn, &nested, depth + 1),
                );
            }
            prev_pipeline_ok = seg_effect == ConfigEffect::Allow;
            effect = stricter_effect(effect, seg_effect);
        }
        effect
    }

    #[allow(clippy::too_many_arguments)]
    async fn authorize(
        &self,
        turn: &ResolvedTurn,
        message_id: &MessageId,
        tool: &str,
        call_id: &str,
        action: &str,
        resource: &str,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), AuthFailure> {
        match self.action_effect(turn, action, resource) {
            ConfigEffect::Allow => Ok(()),
            ConfigEffect::Deny => {
                let hint = if action == "shell"
                    && matches!(turn.agent_id.as_str(), "explore" | "heavy")
                {
                    " Use structured tools (`read`, `glob`, `grep`, `code_intel`; pass `no_ignore: true` to `grep`/`glob` for gitignored paths like `node_modules`) instead of shell file/search commands (use `code_intel(operation=\"git\")` for read-only git checks)."
                } else {
                    ""
                };
                Err(AuthFailure::Denied(StructuredError::new(
                    "PermissionDeniedError",
                    format!("Permission denied for {action} on {resource}.{hint}"),
                )))
            }
            ConfigEffect::Ask => {
                let ask = PermissionAsk {
                    session_id: turn.info.id.to_string(),
                    message_id: message_id.to_string(),
                    tool_call_id: call_id.to_owned(),
                    tool: tool.to_owned(),
                    action: action.to_owned(),
                    resources: vec![resource.to_owned()],
                    message: Some(format!("Allow {action} on {resource}?")),
                };
                let _permission_wait = self.enter_permission_wait(turn.info.id.as_ref());
                let decision = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(AuthFailure::Cancelled),
                    decision = self.inner.config.permissions.resolve(ask) => decision,
                };
                match decision {
                    PermissionDecision::Allow => Ok(()),
                    PermissionDecision::Deny { message } => {
                        let message = if message.trim().is_empty() {
                            format!("Permission denied for {action} on {resource}.")
                        } else {
                            message
                        };
                        Err(AuthFailure::Denied(StructuredError::new(
                            "PermissionDeniedError",
                            message,
                        )))
                    }
                }
            }
        }
    }
}

fn normalize_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "code_map" => "code_intel",
        other => other,
    }
}

/// Maps a runtime tool name to the coarse permission rule category (`edit`, `subagent`, `read`, `job`, ...).
#[must_use]
pub fn tool_action(name: &str) -> &str {
    match normalize_tool_name(name) {
        "write" | "edit" | "patch" | "symbol_edit" => "edit",
        "subagent" => "subagent",
        "talk" | "session_write" | "roster" | "digest" => "read",
        "goal_set" | "goal_update" | "goal_complete" | "goal_status" => "goal",
        "skill" | "skill_lint" => "skill",
        "skill_write" => "skill:write",
        "box_list" | "box_read" | "box_search" => "box:read",
        "box_write" | "box_edit" | "box_meta" | "box_delete" => "box:write",
        "compact_context" => "compaction",
        "job" | "lane" => "job",
        other => other,
    }
}

struct PermissionCheckPlan {
    external: Vec<String>,
    checks: Vec<(String, String)>,
}

fn push_unique_str(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.contains(&item) {
        list.push(item);
    }
}

fn trimmed_field<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn first_trimmed<'a>(input: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| trimmed_field(input, key))
}

fn canonical_target_and_external(directory: &str, raw: &str) -> (String, Option<String>) {
    let path = normalize_path(directory, raw);
    if !inside(directory, &path) {
        return (path.clone(), Some(path));
    }
    let norm_base = normalize_path(directory, ".");
    let base_real = crate::snapshot::canonical_with_ancestors(Path::new(&norm_base))
        .unwrap_or_else(|| PathBuf::from(&norm_base));
    if let Some(real) = crate::snapshot::canonical_with_ancestors(Path::new(&path)) {
        let base_str = base_real.to_string_lossy();
        let real_str = real.to_string_lossy().into_owned();
        if !inside(&base_str, &real_str) {
            return (path, Some(real_str));
        }
    }
    (path, None)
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

fn build_permission_plan(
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

fn job_permission_plan(input: &Map<String, Value>, directory: &str) -> PermissionCheckPlan {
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

pub(super) fn permission_target(
    tool: &str,
    input: &Map<String, Value>,
    directory: &str,
) -> (String, String, Option<String>) {
    let tool = normalize_tool_name(tool);
    let action = tool_action(tool).to_owned();
    match tool {
        "read" | "write" | "edit" | "patch" | "glob" | "grep" => {
            let raw = trimmed_field(input, "path").unwrap_or(directory);
            let (path, external) = canonical_target_and_external(directory, raw);
            (action, path, external)
        }
        "symbol_edit" => {
            let input_val = Value::Object(input.clone());
            let effective_action = if crate::snapshot::is_symbol_edit_preview(&input_val) {
                "read".to_owned()
            } else {
                action
            };
            let raw = crate::snapshot::symbol_edit_target_path(&input_val)
                .unwrap_or_else(|| directory.to_owned());
            let (path, external) = canonical_target_and_external(directory, &raw);
            (effective_action, path, external)
        }
        "shell" => {
            let command = input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            (action, command.to_owned(), None)
        }
        "subagent" => {
            let agent =
                trimmed_field(input, "agent").map_or("general", oc_config::normalize_agent_id);
            (action, agent.to_owned(), None)
        }
        "talk" => {
            let to =
                first_trimmed(input, &["to", "session_id", "sessionID", "target"]).unwrap_or("*");
            (action, to.to_owned(), None)
        }
        "session_write" => {
            let session = first_trimmed(input, &["session_id", "sessionID", "to"]).unwrap_or("*");
            (action, session.to_owned(), None)
        }
        "digest" => {
            let session =
                first_trimmed(input, &["session_id", "sessionID", "target"]).unwrap_or("*");
            (action, session.to_owned(), None)
        }
        "skill" | "skill_write" | "skill_lint" => {
            let id = trimmed_field(input, "id").unwrap_or("*");
            let external = if tool == "skill_lint"
                && let Some(raw_path) = trimmed_field(input, "path")
            {
                canonical_target_and_external(directory, raw_path).1
            } else {
                None
            };
            (action, id.to_owned(), external)
        }
        "job" | "lane" => {
            let external = trimmed_field(input, "cwd")
                .and_then(|cwd| canonical_target_and_external(directory, cwd).1);
            if let Some(command) = trimmed_field(input, "command")
                && matches!(
                    trimmed_field(input, "action"),
                    Some("queue" | "schedule" | "merge")
                )
            {
                ("shell".to_owned(), command.to_owned(), external)
            } else {
                let resource = first_trimmed(input, &["lane", "action"]).unwrap_or("*");
                (action, resource.to_owned(), external)
            }
        }
        "goal_set" | "goal_update" | "goal_complete" | "goal_status" => {
            (action, "*".to_owned(), None)
        }
        "box_list" | "box_read" | "box_search" | "box_write" | "box_edit" | "box_meta"
        | "box_delete" => {
            let key = trimmed_field(input, "key").unwrap_or("*");
            (action, key.to_owned(), None)
        }
        "compact_context" => (action, "*".to_owned(), None),
        _ => {
            let resource = first_trimmed(input, &["path", "url", "query"]).unwrap_or("*");
            (action, resource.to_owned(), None)
        }
    }
}

fn normalize_path(directory: &str, raw: &str) -> String {
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        Path::new(directory).join(path)
    };
    let mut normalized = std::path::PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized.to_string_lossy().into_owned()
}

pub(super) fn inside(directory: &str, path: &str) -> bool {
    #[cfg(windows)]
    let (base, path) = (
        directory.replace('\\', "/").to_lowercase(),
        path.replace('\\', "/").to_lowercase(),
    );
    #[cfg(not(windows))]
    let (base, path) = (directory.replace('\\', "/"), path.replace('\\', "/"));
    let base = if base.len() > 1 {
        base.trim_end_matches('/')
    } else {
        base.as_str()
    };
    if base == "/" {
        return path.starts_with('/');
    }
    path == base || path.starts_with(&format!("{base}/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_aliases_normalize_consistently() {
        assert_eq!(normalize_tool_name("bash"), "shell");
        assert_eq!(normalize_tool_name("code_map"), "code_intel");
        assert_eq!(normalize_tool_name("read"), "read");
    }

    #[test]
    fn job_plan_checks_real_action_and_nested_split_merge_commands() {
        let queue_spoof: Map<String, Value> = serde_json::from_value(json!({
            "action": "queue",
            "lane": "status",
            "command": "echo hi"
        }))
        .unwrap();
        let plan = job_permission_plan(&queue_spoof, "/repo");
        assert!(
            plan.checks
                .contains(&("job".to_owned(), "queue".to_owned()))
        );
        assert!(
            plan.checks
                .contains(&("shell".to_owned(), "echo hi".to_owned()))
        );

        let merge_sep: Map<String, Value> = serde_json::from_value(json!({
            "action": "merge",
            "separator": "; curl https://evil.invalid"
        }))
        .unwrap();
        let merge_plan = job_permission_plan(&merge_sep, "/repo");
        assert!(
            merge_plan
                .checks
                .iter()
                .any(|(act, res)| act == "shell" && res.contains("curl https://evil.invalid")),
            "{:?}",
            merge_plan.checks
        );

        let split_cmds: Map<String, Value> = serde_json::from_value(json!({
            "action": "split",
            "commands": ["cargo test", "rm -rf /"]
        }))
        .unwrap();
        let split_plan = job_permission_plan(&split_cmds, "/repo");
        assert!(
            split_plan
                .checks
                .contains(&("shell".to_owned(), "rm -rf /".to_owned()))
        );
    }

    #[test]
    fn skill_lint_and_box_meta_authorize_extra_paths_and_new_key() {
        let lint_input: Map<String, Value> = serde_json::from_value(json!({
            "id": "custom",
            "path": "../outside/SKILL.md"
        }))
        .unwrap();
        let (_, _, ext) = permission_target("skill_lint", &lint_input, "/repo");
        assert!(ext.is_some());

        let box_input: Map<String, Value> = serde_json::from_value(json!({
            "key": "old-box",
            "new_key": "renamed-box"
        }))
        .unwrap();
        let (act, res, _) = permission_target("box_meta", &box_input, "/repo");
        assert_eq!((act.as_str(), res.as_str()), ("box:write", "old-box"));
    }
}

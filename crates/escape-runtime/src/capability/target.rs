use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::actions::{normalize_tool_name, tool_action};

pub(crate) fn trimmed_field<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn first_trimmed<'a>(input: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| trimmed_field(input, key))
}

pub(crate) fn canonical_target_and_external(
    directory: &str,
    raw: &str,
) -> (String, Option<String>) {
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

pub(crate) fn permission_target(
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
                trimmed_field(input, "agent").map_or("general", escape_config::normalize_agent_id);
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
        "automation_create" | "automation_list" | "automation_pause" | "automation_resume"
        | "automation_delete" => {
            let id = trimmed_field(input, "id").unwrap_or("*");
            (action, id.to_owned(), None)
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
    let mut normalized = PathBuf::new();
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

pub(crate) fn inside(directory: &str, path: &str) -> bool {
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

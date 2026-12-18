//! Deterministic `pre_tool_use` policy gate for credential artifact access.
//!
//! Path/token-aware per `docs/34-mission-runtime.md` §4.1: each tool inspects
//! only path-valued fields or parsed file operands. Prompts, regex patterns,
//! patch hunk bodies, echo strings and heredoc prose are never treated as file
//! paths.

#![allow(clippy::result_large_err)] // frozen `Result<(), escape_types::PolicyDenial>` contract.

use escape_types::{PolicyAlternative, PolicyDenial};
use serde_json::{Map, Value};

use super::operands::scan_shell_command;
use super::protection::{protected_glob_operand, protected_path_operand};

/// Description used for the `none` alternative on protected-artifact denials.
const PROTECTED_ARTIFACT_ALTERNATIVE: &str =
    "Protected credential artifacts cannot be accessed by tools.";

fn protected_denial(tool: &str, action: &str, resource: &str, marker: &str) -> PolicyDenial {
    PolicyDenial::new(
        "protected_artifact",
        action,
        resource,
        PolicyAlternative::none(PROTECTED_ARTIFACT_ALTERNATIVE),
        format!(
            "Blocked by deterministic pre_tool_use policy: tool `{tool}` may not access protected credential artifact `{marker}`."
        ),
        "sandbox",
    )
    .with_tool(tool)
}

fn check_path_operand(tool: &str, action: &str, operand: &str) -> Result<(), PolicyDenial> {
    if let Some(marker) = protected_path_operand(operand) {
        return Err(protected_denial(tool, action, operand, marker));
    }
    Ok(())
}

fn check_glob_operand(tool: &str, action: &str, pattern: &str) -> Result<(), PolicyDenial> {
    if let Some(marker) = protected_glob_operand(pattern) {
        return Err(protected_denial(tool, action, pattern, marker));
    }
    Ok(())
}

fn check_string_field(
    tool: &str,
    action: &str,
    input: &Map<String, Value>,
    field: &str,
) -> Result<(), PolicyDenial> {
    if let Some(value) = input.get(field).and_then(Value::as_str) {
        check_path_operand(tool, action, value)?;
    }
    Ok(())
}

fn check_glob_field(
    tool: &str,
    action: &str,
    input: &Map<String, Value>,
    field: &str,
) -> Result<(), PolicyDenial> {
    if let Some(value) = input.get(field).and_then(Value::as_str) {
        check_glob_operand(tool, action, value)?;
    }
    Ok(())
}

fn check_string_array(
    tool: &str,
    action: &str,
    input: &Map<String, Value>,
    field: &str,
) -> Result<(), PolicyDenial> {
    if let Some(items) = input.get(field).and_then(Value::as_array) {
        for item in items {
            if let Some(value) = item.as_str() {
                check_path_operand(tool, action, value)?;
            }
        }
    }
    Ok(())
}

fn check_shell_command(tool: &str, action: &str, command: &str) -> Result<(), PolicyDenial> {
    if let Some((resource, marker)) = scan_shell_command(command) {
        return Err(protected_denial(tool, action, &resource, marker));
    }
    Ok(())
}

fn check_shell_commands(
    tool: &str,
    action: &str,
    input: &Map<String, Value>,
) -> Result<(), PolicyDenial> {
    if let Some(command) = input.get("command").and_then(Value::as_str) {
        check_shell_command(tool, action, command)?;
    }
    if let Some(items) = input.get("commands").and_then(Value::as_array) {
        for item in items {
            if let Some(command) = item.as_str() {
                check_shell_command(tool, action, command)?;
            }
        }
    }
    Ok(())
}

fn check_symbol_edit_targets(
    tool: &str,
    action: &str,
    input: &Map<String, Value>,
) -> Result<(), PolicyDenial> {
    for field in ["path", "file", "target"] {
        check_string_field(tool, action, input, field)?;
    }
    if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        for edit in edits {
            if let Some(object) = edit.as_object() {
                for field in ["path", "file", "target"] {
                    if let Some(value) = object.get(field).and_then(Value::as_str) {
                        check_path_operand(tool, action, value)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn patch_target_paths(patch_text: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for line in patch_text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line
            .strip_prefix("*** Update File:")
            .or_else(|| line.strip_prefix("*** Add File:"))
            .or_else(|| line.strip_prefix("*** Move to:"))
            .or_else(|| line.strip_prefix("*** Delete File:"))
        {
            let target = rest.trim();
            if !target.is_empty() {
                paths.push(target.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            let mut target = rest.trim();
            if let Some((head, _)) = target.split_once('\t') {
                target = head.trim();
            }
            if let Some(stripped) = target.strip_prefix("b/") {
                target = stripped;
            } else if let Some(stripped) = target.strip_prefix("a/") {
                target = stripped;
            }
            if !target.is_empty() && target != "/dev/null" {
                paths.push(target.to_owned());
            }
        }
    }
    paths
}

fn url_path_component(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let no_fragment = trimmed.split('#').next().unwrap_or(trimmed);
    let no_query = no_fragment.split('?').next().unwrap_or(no_fragment);
    if let Some(idx) = no_query.find("://") {
        let rest = &no_query[idx + 3..];
        if rest.starts_with('/') {
            return Some(rest.to_owned());
        }
        let slash = rest.find('/')?;
        return Some(rest[slash..].to_owned());
    }
    no_query.contains('/').then(|| no_query.to_owned())
}

/// Deterministic `pre_tool_use` policy gate that returns a structured
/// [`PolicyDenial`] (reason code `protected_artifact`, source `sandbox`).
pub fn pre_tool_use_secret_guard_denial(
    tool: &str,
    input: &Map<String, Value>,
) -> Result<(), PolicyDenial> {
    match tool {
        "read" | "skill_lint" => {
            check_string_field(tool, "fs.read", input, "path")?;
        }
        "write" | "edit" => {
            check_string_field(tool, "fs.write", input, "path")?;
        }
        "symbol_edit" => {
            check_symbol_edit_targets(tool, "fs.write", input)?;
        }
        "patch" => {
            if let Some(patch_text) = input.get("patchText").and_then(Value::as_str) {
                for target in patch_target_paths(patch_text) {
                    check_path_operand(tool, "fs.write", &target)?;
                }
            }
        }
        "glob" => {
            check_string_field(tool, "fs.search", input, "path")?;
            check_glob_field(tool, "fs.search", input, "pattern")?;
        }
        "grep" => {
            check_string_field(tool, "fs.search", input, "path")?;
            check_glob_field(tool, "fs.search", input, "include")?;
        }
        "code_intel" | "code_map" => {
            check_string_field(tool, "fs.search", input, "path")?;
            check_string_array(tool, "fs.search", input, "files")?;
            check_string_array(tool, "fs.search", input, "paths")?;
        }
        "shell" | "lane" => {
            check_shell_commands(tool, "process.exec", input)?;
            for field in ["workdir", "cwd"] {
                check_string_field(tool, "process.exec", input, field)?;
            }
        }
        "job" => {
            check_shell_commands(tool, "process.exec", input)?;
            for field in ["cwd", "workdir"] {
                check_string_field(tool, "process.exec", input, field)?;
            }
        }
        "webfetch" => {
            if let Some(url) = input.get("url").and_then(Value::as_str)
                && let Some(path) = url_path_component(url)
            {
                check_path_operand(tool, "fs.read", &path)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Deterministic `pre_tool_use` policy gate blocking reads or shell access to
/// sensitive local credential stores.
///
/// Returns the denial message for compatibility callers; new callers that need
/// structured fields use [`pre_tool_use_secret_guard_denial`].
pub fn pre_tool_use_secret_guard(tool: &str, input: &Map<String, Value>) -> Result<(), String> {
    pre_tool_use_secret_guard_denial(tool, input).map_err(|denial| denial.message)
}

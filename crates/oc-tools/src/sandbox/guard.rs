//! Deterministic `pre_tool_use` policy gate for credential artifact access.

use serde_json::{Map, Value};

use super::protection::matched_protected_marker;

/// Deterministic `pre_tool_use` policy gate blocking reads or shell access to
/// sensitive local credential stores.
pub fn pre_tool_use_secret_guard(tool: &str, input: &Map<String, Value>) -> Result<(), String> {
    let inspect_str = |text: &str| -> Result<(), String> {
        if let Some(marker) = matched_protected_marker(text) {
            return Err(format!(
                "Blocked by deterministic pre_tool_use policy: tool `{tool}` may not access protected credential artifact `{marker}`."
            ));
        }
        Ok(())
    };
    let inspect_array_field = |field: &str| -> Result<(), String> {
        if let Some(items) = input.get(field).and_then(Value::as_array) {
            for item in items {
                if let Some(text) = item.as_str() {
                    inspect_str(text)?;
                }
            }
        }
        Ok(())
    };
    match tool {
        "read" | "write" | "edit" => {
            if let Some(path) = input.get("path").and_then(Value::as_str) {
                inspect_str(path)?;
            }
        }
        "symbol_edit" => {
            for field in ["path", "file", "symbol", "target"] {
                if let Some(val) = input.get(field).and_then(Value::as_str) {
                    inspect_str(val)?;
                }
            }
            if let Some(edits) = input.get("edits").and_then(Value::as_array) {
                for edit in edits {
                    if let Some(obj) = edit.as_object() {
                        for field in ["path", "file", "symbol", "target"] {
                            if let Some(val) = obj.get(field).and_then(Value::as_str) {
                                inspect_str(val)?;
                            }
                        }
                    }
                }
            }
        }
        "glob" | "grep" => {
            for field in ["path", "pattern", "include"] {
                if let Some(value) = input.get(field).and_then(Value::as_str) {
                    inspect_str(value)?;
                }
            }
        }
        "patch" => {
            if let Some(patch) = input.get("patchText").and_then(Value::as_str) {
                inspect_str(patch)?;
            }
        }
        "shell" | "lane" => {
            for field in ["command", "workdir"] {
                if let Some(cmd) = input.get(field).and_then(Value::as_str) {
                    inspect_str(cmd)?;
                }
            }
        }
        "job" => {
            for field in ["command", "prompt", "cwd", "separator"] {
                if let Some(val) = input.get(field).and_then(Value::as_str) {
                    inspect_str(val)?;
                }
            }
            inspect_array_field("commands")?;
        }
        "code_intel" | "code_map" => {
            for field in ["path", "query", "grep_in"] {
                if let Some(val) = input.get(field).and_then(Value::as_str) {
                    inspect_str(val)?;
                }
            }
            inspect_array_field("files")?;
            inspect_array_field("paths")?;
        }
        "webfetch" | "websearch" => {
            for field in ["url", "query"] {
                if let Some(val) = input.get(field).and_then(Value::as_str) {
                    inspect_str(val)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

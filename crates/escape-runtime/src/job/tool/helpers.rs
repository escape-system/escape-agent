//! Shared argument parsing and result helpers for the `job` tool.

use escape_tools::{ToolContext, ToolError, ToolResult, util};
use serde_json::Value;

pub(super) fn ok_json(output: Value) -> ToolResult {
    ToolResult::new(
        Some(serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())),
        None,
        Some(output),
    )
}

pub(super) fn resolve_cwd(
    ctx: &ToolContext,
    input: &Value,
) -> Result<std::path::PathBuf, ToolError> {
    Ok(match util::optional_string(input, "cwd")? {
        Some(value) => util::resolve_from(&ctx.cwd, &value),
        None => ctx.cwd.clone(),
    })
}

pub(super) fn optional_target_job_id(input: &Value) -> Result<Option<String>, ToolError> {
    if let Some(id) = util::optional_string(input, "job_id")?.filter(|v| !v.is_empty()) {
        return Ok(Some(id));
    }
    Ok(util::optional_string(input, "ticket")?.filter(|v| !v.is_empty()))
}

pub(super) fn target_job_id(input: &Value) -> Result<String, ToolError> {
    optional_target_job_id(input)?
        .ok_or_else(|| ToolError::new("Invalid arguments: missing required argument `job_id`"))
}

pub(super) fn string_array(input: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_owned).ok_or_else(|| {
                    ToolError::new(format!(
                        "Invalid arguments: `{key}` entries must be strings"
                    ))
                })
            })
            .collect(),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be an array of strings"
        ))),
    }
}

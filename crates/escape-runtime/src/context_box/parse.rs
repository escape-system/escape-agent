use escape_store::StoreError;
use escape_tools::ToolError;
use serde_json::Value;

use crate::runtime::Runtime;

pub(super) fn store_error(error: &StoreError) -> ToolError {
    ToolError::new(error.to_string())
}

pub(super) fn required_str(input: &Value, key: &str) -> Result<String, ToolError> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::new(format!("`{key}` is required and must be non-empty")))
}

pub(super) fn optional_str(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(super) fn optional_bool(input: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ToolError::new(format!("`{key}` must be a boolean"))),
    }
}

pub(super) fn optional_i64(input: &Value, key: &str) -> Result<Option<i64>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| ToolError::new(format!("`{key}` must be an integer"))),
        Some(_) => Err(ToolError::new(format!("`{key}` must be an integer"))),
    }
}

pub(super) fn optional_enum(
    input: &Value,
    key: &str,
    allowed: &[&str],
    err: &str,
) -> Result<Option<String>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.trim().is_empty() => Ok(None),
        Some(Value::String(value)) if allowed.contains(&value.trim()) => {
            Ok(Some(value.trim().to_owned()))
        }
        Some(_) => Err(ToolError::new(err.to_owned())),
    }
}

pub(super) fn optional_string_array(
    input: &Value,
    key: &str,
) -> Result<Option<Vec<String>>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ToolError::new(format!("`{key}` must be strings")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(ToolError::new(format!("`{key}` must be an array"))),
    }
}

pub(super) async fn load_session_info(
    runtime: &Runtime,
    session_id: &str,
) -> Result<escape_types::SessionInfo, ToolError> {
    let info = runtime
        .inner
        .config
        .store
        .get_session(session_id)
        .await
        .map_err(|error| store_error(&error))?
        .ok_or_else(|| ToolError::new(format!("session `{session_id}` no longer exists")))?;
    Runtime::parse_session(&info).map_err(|error| ToolError::new(error.to_string()))
}

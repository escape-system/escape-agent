//! Internal HTTP bridge endpoints backing spawned `escape-agent mcp` stdio helpers
//! for Antigravity ACP sessions (`/api/experimental/mcp/*`).

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use escape_types::ApiError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::data::{query_error, runtime_error, schema_error};
use crate::error::ErrorResponse;

/// Query parameters for `GET /api/experimental/mcp/tools`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolsQuery {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    #[serde(default = "default_direct_tools")]
    direct_tools: bool,
}

const fn default_direct_tools() -> bool {
    true
}

/// Request payload for `POST /api/experimental/mcp/tools/call`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallBody {
    #[serde(rename = "sessionID")]
    session_id: String,
    #[serde(default = "default_direct_tools")]
    direct_tools: bool,
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct McpToolDescriptor {
    name: String,
    description: String,
    parameters: Value,
}

/// `GET /api/experimental/mcp/tools`
pub async fn list_tools(
    State(state): State<AppState>,
    query: Result<Query<McpToolsQuery>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(query) = query.map_err(|err| ErrorResponse::from(query_error(err)))?;
    let session_id = query
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("sessionID is required"))?;
    let runtime = state.runtime().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "Session runtime is not attached",
        ))
    })?;
    let defs = runtime
        .mcp_bridge_tool_definitions(session_id, query.direct_tools)
        .await
        .map_err(runtime_error)?;
    let tools: Vec<McpToolDescriptor> = defs
        .into_iter()
        .map(|def| McpToolDescriptor {
            name: def.name,
            description: def.description,
            parameters: def.parameters,
        })
        .collect();
    Ok(Json(json!({ "data": { "tools": tools } })))
}

/// `POST /api/experimental/mcp/tools/call`
pub async fn call_tool(
    State(state): State<AppState>,
    body: Result<Json<McpToolCallBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|err| ErrorResponse::from(schema_error(err)))?;
    let session_id = body.session_id.trim();
    if session_id.is_empty() {
        return Err(ApiError::bad_request("sessionID must not be empty").into());
    }
    let tool_name = body.name.trim();
    if tool_name.is_empty() {
        return Err(ApiError::bad_request("name must not be empty").into());
    }
    let runtime = state.runtime().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "Session runtime is not attached",
        ))
    })?;
    let input = if body.arguments.is_null() {
        json!({})
    } else {
        body.arguments
    };
    let outcome = runtime
        .mcp_bridge_call_tool(session_id, body.direct_tools, tool_name, input)
        .await
        .map_err(runtime_error)?;
    let data = match outcome {
        Ok(res) => {
            let mut map = serde_json::Map::new();
            map.insert("isError".to_owned(), Value::Bool(false));
            if let Some(output) = res.output {
                map.insert("output".to_owned(), Value::String(output));
            }
            if let Some(content) = res.content {
                map.insert("content".to_owned(), content);
            }
            if let Some(metadata) = res.metadata {
                map.insert("metadata".to_owned(), metadata);
            }
            Value::Object(map)
        }
        Err(err) => {
            let mut map = serde_json::Map::new();
            map.insert("isError".to_owned(), Value::Bool(true));
            map.insert("output".to_owned(), Value::String(err.message));
            if let Some(metadata) = err.metadata {
                map.insert("metadata".to_owned(), metadata);
            }
            Value::Object(map)
        }
    };
    Ok(Json(json!({ "data": data })))
}

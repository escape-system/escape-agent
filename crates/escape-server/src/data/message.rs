//! Message transcript routes.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use escape_store::{MessageQuery, Order};
use escape_types::ApiError;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::{cursor_value, query_error, require_store, session_not_found};
use crate::error::ErrorResponse;

/// `GET /api/session/:sid/message`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageParams {
    limit: Option<usize>,
    order: Option<String>,
    cursor: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    view: Option<String>,
}

/// `GET /api/session/:sid/message`
pub async fn list(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    params: Result<Query<MessageParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let store = require_store(&state)?;
    store
        .session_node(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;

    let order = match params.order.as_deref() {
        Some("asc") => Order::Asc,
        None | Some("desc") => Order::Desc,
        Some(other) => {
            return Err(ApiError::new(
                400,
                "BadRequestError",
                format!("Invalid order {other:?}; expected asc or desc"),
            )
            .into());
        }
    };

    let compact = match params.view.as_deref() {
        None | Some("full") => false,
        Some("compact") => true,
        Some(other) => {
            return Err(ApiError::new(
                400,
                "BadRequestError",
                format!("Invalid view {other:?}; expected full or compact"),
            )
            .into());
        }
    };

    let mut page = store
        .list_messages(MessageQuery {
            session_id: session_id.clone(),
            limit: params.limit.unwrap_or(0),
            order,
            cursor: params.cursor,
            kind: params.kind,
        })
        .await?;

    if compact {
        for message in &mut page.items {
            compact_message(message);
        }
    }

    Ok(Json(json!({
        "data": page.items,
        "cursor": cursor_value(page.cursor),
    })))
}

const COMPACT_INLINE_DATA_MIN_BYTES: usize = 256;

fn compact_message(message: &mut Value) {
    let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for part in parts {
        if part.get("type").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        let Some(state) = part.get_mut("state").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(metadata) = state.get_mut("metadata").and_then(Value::as_object_mut) {
            let mut stripped_patch = false;
            if let Some(files) = metadata.get_mut("files").and_then(Value::as_array_mut) {
                for file in files {
                    if let Some(obj) = file.as_object_mut()
                        && obj
                            .get("patch")
                            .and_then(Value::as_str)
                            .is_some_and(|patch| !patch.is_empty())
                    {
                        obj.insert("patch".to_owned(), Value::String(String::new()));
                        stripped_patch = true;
                    }
                }
            }
            if stripped_patch {
                metadata.insert("patchOmitted".to_owned(), Value::Bool(true));
            }
        }
        if let Some(content) = state.get_mut("content").and_then(Value::as_array_mut) {
            for item in content {
                let Some(obj) = item.as_object_mut() else {
                    continue;
                };
                match obj.get("type").and_then(Value::as_str) {
                    Some("file") => {
                        if let Some(url) = obj.get("url").and_then(Value::as_str)
                            && let Some(marker) = compact_data_uri(url)
                        {
                            obj.insert("url".to_owned(), Value::String(marker));
                        }
                    }
                    Some("text") => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str)
                            && let Some(cleaned) = strip_embedded_data_uris(text)
                        {
                            obj.insert("text".to_owned(), Value::String(cleaned));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn compact_data_uri(value: &str) -> Option<String> {
    let rest = value.strip_prefix("data:")?;
    let (header, payload) = rest.split_once(',')?;
    if !header.ends_with(";base64") || payload.len() < COMPACT_INLINE_DATA_MIN_BYTES {
        return None;
    }
    let mime = header.strip_suffix(";base64").unwrap_or("binary");
    let approx_bytes = payload.len() * 3 / 4;
    Some(format!("[omitted {mime} data: {approx_bytes} bytes]"))
}

fn strip_embedded_data_uris(text: &str) -> Option<String> {
    if !text.contains(";base64,") {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut changed = false;
    while let Some(rel) = text[cursor..].find("data:") {
        let start = cursor + rel;
        let tail = &text[start + 5..];
        let Some((header, rest)) = tail.split_once(";base64,") else {
            out.push_str(&text[cursor..start + 5]);
            cursor = start + 5;
            continue;
        };
        if header.len() > 80 || header.contains(char::is_whitespace) {
            out.push_str(&text[cursor..start + 5]);
            cursor = start + 5;
            continue;
        }
        let b64_len = rest
            .bytes()
            .take_while(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-')
            })
            .count();
        if b64_len < COMPACT_INLINE_DATA_MIN_BYTES {
            out.push_str(&text[cursor..start + 5]);
            cursor = start + 5;
            continue;
        }
        out.push_str(&text[cursor..start]);
        let approx_bytes = b64_len * 3 / 4;
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!("[omitted {header} data: {approx_bytes} bytes]"),
        );
        cursor = start + 5 + header.len() + ";base64,".len() + b64_len;
        changed = true;
    }
    if !changed {
        return None;
    }
    out.push_str(&text[cursor..]);
    Some(out)
}

/// `GET /api/experimental/message/search`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSearchParams {
    q: Option<String>,
    limit: Option<usize>,
}

/// `GET /api/experimental/message/search`
pub async fn search(
    State(state): State<AppState>,
    params: Result<Query<MessageSearchParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let store = require_store(&state)?;
    let query = params.q.unwrap_or_default();
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Json(json!({ "data": [] })));
    }
    let hits = store
        .search_messages_fts(trimmed, params.limit.unwrap_or(20))
        .await?;
    Ok(Json(json!({ "data": hits })))
}

/// `GET /api/session/:sid/message/:mid`
pub async fn get(
    Path((session_id, message_id)): Path<(String, String)>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let store = require_store(&state)?;
    let message = store.get_message(&session_id, &message_id).await?;
    let Some(message) = message else {
        return Err(ApiError::not_found(
            "MessageNotFoundError",
            format!("Message not found: {message_id}"),
        )
        .with("sessionID", json!(session_id))
        .with("messageID", json!(message_id))
        .into());
    };
    Ok(Json(json!({ "data": message })))
}

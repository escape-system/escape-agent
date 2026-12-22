//! `POST /api/experimental/session/import`.

use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::HeaderMap;
use escape_store::{NewMessage, NewSession};
use escape_types::{ApiError, MessageId, now_millis};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::location;
use crate::data::{require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;

use super::common::{STRIPPED_METADATA_KEYS, message_body, non_null, remap_keep_id, time_of};

const GOOSE_APPROVAL_OPERATION: &str = "tool_approval";
const GOOSE_EXECUTABLE_KEY: &str = "goose.executable";

const STRIPPED_APPROVAL_KEYS: [&str; 14] = [
    "pendingApproval",
    "pendingApprovals",
    "pendingConfirmation",
    "pendingConfirmations",
    "pendingPermission",
    "pendingPermissions",
    "pendingForm",
    "pendingForms",
    "tool_approval",
    "toolApproval",
    "toolConfirmation",
    "tool_confirmation",
    "approvalRequest",
    "approval_request",
];

const DROPPED_MESSAGE_TYPES: [&str; 14] = [
    "action_required",
    "action-required",
    "actionRequired",
    "approval",
    "permission",
    "permission_request",
    "permission-request",
    "tool_confirmation",
    "tool-confirmation",
    "tool_confirmation_response",
    "tool-confirmation-response",
    "form",
    "form_request",
    "form-request",
];

const DROPPED_CONTENT_TYPES: [&str; 21] = [
    "action_required",
    "action-required",
    "actionRequired",
    "tool_confirmation",
    "tool-confirmation",
    "toolConfirmation",
    "tool_confirmation_response",
    "tool-confirmation-response",
    "toolConfirmationResponse",
    "permission",
    "permission_request",
    "permission-request",
    "permissionRequest",
    "approval",
    "approval_request",
    "approval-request",
    "approvalRequest",
    "form",
    "form_request",
    "form-request",
    "formRequest",
];

struct SanitizedMessage {
    kind: String,
    old_id: Option<String>,
    data: Value,
    time_created: i64,
}

fn strip_approval_operations(metadata: &mut serde_json::Map<String, Value>) -> bool {
    let Some(operations) = metadata
        .get_mut("operations")
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    let removed = operations.remove(GOOSE_APPROVAL_OPERATION).is_some();
    if operations.is_empty() {
        metadata.remove("operations");
    }
    removed
}

fn strip_approval_keys(map: &mut serde_json::Map<String, Value>) -> bool {
    let mut removed = false;
    for key in STRIPPED_APPROVAL_KEYS {
        removed |= map.remove(key).is_some();
    }
    removed
}

fn sanitize_session_metadata(raw: Option<&Value>) -> Option<Value> {
    let mut map = non_null(raw)?.as_object()?.clone();
    let mut removed = false;
    for key in STRIPPED_METADATA_KEYS {
        removed |= map.remove(key).is_some();
    }
    removed |= strip_approval_keys(&mut map);
    removed |= strip_approval_operations(&mut map);
    if removed && map.is_empty() {
        None
    } else {
        Some(Value::Object(map))
    }
}

fn sanitize_content_part(part: &mut Value) -> bool {
    let Some(obj) = part.as_object_mut() else {
        return true;
    };
    if obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| DROPPED_CONTENT_TYPES.contains(&kind))
    {
        return false;
    }
    if obj.get("executed").and_then(Value::as_bool) == Some(false) {
        obj.remove("executed");
    }
    for meta_key in ["tool_meta", "toolMeta"] {
        let should_remove = obj
            .get_mut(meta_key)
            .and_then(Value::as_object_mut)
            .is_some_and(|meta| meta.remove(GOOSE_EXECUTABLE_KEY).is_some() && meta.is_empty());
        if should_remove {
            obj.remove(meta_key);
        }
    }
    if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
        let mut removed = strip_approval_keys(meta);
        removed |= meta.remove(GOOSE_EXECUTABLE_KEY).is_some();
        removed |= strip_approval_operations(meta);
        if removed && meta.is_empty() {
            obj.remove("metadata");
        }
    }
    true
}

fn has_fallback_body(map: &serde_json::Map<String, Value>) -> bool {
    map.get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
        || map
            .get("summary")
            .and_then(Value::as_str)
            .is_some_and(|summary| !summary.is_empty())
        || map.contains_key("error")
}

fn has_non_content_body(map: &serde_json::Map<String, Value>) -> bool {
    const BODY_KEYS: [&str; 12] = [
        "text", "summary", "error", "files", "agents", "skills", "command", "output", "outcome",
        "model", "location", "agent",
    ];
    BODY_KEYS.iter().any(|key| map.contains_key(*key))
}

fn sanitize_imported_message(message: &Value, default_time: i64) -> Option<SanitizedMessage> {
    let kind = message
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if DROPPED_MESSAGE_TYPES.contains(&kind) {
        return None;
    }
    let old_id = message
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let mut data = message_body(message);
    if let Some(map) = data.as_object_mut() {
        let mut had_approval_note = strip_approval_keys(map);
        if map.get("executed").and_then(Value::as_bool) == Some(false) {
            map.remove("executed");
        }
        if let Some(meta) = map.get_mut("metadata").and_then(Value::as_object_mut) {
            let mut meta_removed = strip_approval_keys(meta);
            let ops_removed = strip_approval_operations(meta);
            had_approval_note |= ops_removed;
            meta_removed |= ops_removed;
            if let Some(inference) = meta.get_mut("inference").and_then(Value::as_object_mut) {
                let mut inf_removed = inference.remove("provider_session_id").is_some();
                inf_removed |= inference.remove("providerSessionID").is_some();
                meta_removed |= inf_removed;
                if inf_removed && inference.is_empty() {
                    meta.remove("inference");
                }
            }
            if meta_removed && meta.is_empty() {
                map.remove("metadata");
            }
        }
        if let Some(content) = map.get_mut("content").and_then(Value::as_array_mut) {
            let had_content = !content.is_empty();
            content.retain_mut(sanitize_content_part);
            if (had_content || had_approval_note) && content.is_empty() && !has_fallback_body(map) {
                return None;
            }
        } else if had_approval_note && !has_non_content_body(map) {
            return None;
        }
    }
    Some(SanitizedMessage {
        kind: kind.to_owned(),
        old_id,
        data,
        time_created: time_of(message).unwrap_or(default_time),
    })
}

#[derive(Debug, Deserialize)]
pub struct ImportBody {
    info: Value,
    messages: Vec<Value>,
    #[serde(default)]
    location: Option<ImportLocation>,
}

#[derive(Debug, Deserialize)]
pub struct ImportLocation {
    directory: String,
}

#[allow(clippy::too_many_lines)] // one linear create-then-copy handler; splitting hides rollback
pub async fn import(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ImportBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let info = body
        .info
        .as_object()
        .cloned()
        .ok_or_else(|| ApiError::new(400, "InvalidRequestError", "info must be an object"))?;
    let session_id = info
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ApiError::new(400, "InvalidRequestError", "info.id is required"))?
        .to_owned();
    let parent_id = info
        .get("parentID")
        .and_then(Value::as_str)
        .filter(|parent| !parent.is_empty())
        .map(str::to_owned);

    let store = require_store(&state)?;
    if store.get_session(&session_id).await?.is_some() {
        return Err(ApiError::conflict(format!("Session {session_id} already exists")).into());
    }
    if let Some(parent) = &parent_id
        && store.get_session(parent).await?.is_none()
    {
        return Err(session_not_found(parent).into());
    }
    for message in &body.messages {
        let kind = message.get("type").and_then(Value::as_str);
        if kind.is_none_or(str::is_empty) {
            return Err(
                ApiError::new(400, "InvalidRequestError", "each message needs a type").into(),
            );
        }
    }

    let requested = body
        .location
        .as_ref()
        .map(|location| location.directory.as_str())
        .or_else(|| {
            info.get("location")
                .and_then(|location| location.get("directory"))
                .and_then(Value::as_str)
        });
    let resolved = location::resolve(&state, &headers, requested, None);
    if !resolved.path().is_dir() {
        return Err(ApiError::not_found(
            "LocationNotFoundError",
            format!("Directory not found: {}", resolved.directory),
        )
        .with("location", json!({ "directory": resolved.directory }))
        .into());
    }

    let time_created = info
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(Value::as_i64)
        .unwrap_or_else(now_millis);
    let session = store
        .create_session(NewSession {
            id: session_id.clone(),
            parent_id,
            project_id: resolved.project.id.as_str().to_owned(),
            directory: resolved.directory.clone(),
            title: info.get("title").and_then(Value::as_str).map(str::to_owned),
            agent: info.get("agent").and_then(Value::as_str).map(str::to_owned),
            model: non_null(info.get("model")),
            metadata: sanitize_session_metadata(info.get("metadata")),
            permissions: non_null(info.get("permissions")),
            time_created,
        })
        .await?;

    // Sanitize messages before assigning fresh ids so dropped approval/form
    // messages never reserve identities or receive compaction `keepID` links.
    let sanitized_messages: Vec<SanitizedMessage> = body
        .messages
        .iter()
        .filter_map(|message| sanitize_imported_message(message, time_created))
        .collect();

    // `session_message.id` is a database-wide primary key, while
    // `append_message` only checks duplicates inside the target session, so a
    // transcript imported next to its source would collide. Assign every copied
    // message a fresh identity and remap compaction `keepID` references, as fork
    // does.
    let mut identities: HashMap<String, String> = HashMap::new();
    for message in &sanitized_messages {
        if let Some(old) = message.old_id.as_deref() {
            identities.insert(old.to_owned(), MessageId::new().into_inner());
        }
    }

    for mut message in sanitized_messages {
        let id = message
            .old_id
            .as_ref()
            .and_then(|old| identities.get(old))
            .cloned()
            .unwrap_or_else(|| MessageId::new().into_inner());
        if message.kind == "compaction" {
            remap_keep_id(&mut message.data, &identities);
        }
        let appended = store
            .append_message(NewMessage {
                id,
                session_id: session_id.clone(),
                kind: message.kind,
                data: message.data,
                time_created: message.time_created,
            })
            .await;
        if let Err(error) = appended {
            // A half-imported session would be worse than no import at all.
            // `create_session` and every `append_message` commit in their own
            // transaction, so nothing encloses this rollback: when it fails the
            // session row plus the messages copied so far stay committed and are
            // fully usable (list, export, prompt). That cannot be reported
            // through the wire shape here without changing the status mapping,
            // so it is logged at `error!` and the *original* append error is
            // returned. Delete the session manually if this fires.
            if let Err(rollback) = store.delete_session(&session_id).await {
                tracing::error!(
                    session = %session_id,
                    error = %rollback,
                    "import rollback failed: the session may remain partially imported"
                );
            }
            return Err(error.into());
        }
    }

    Ok(Json(json!({ "data": session })))
}

//! Prompt admission: `/prompt`, `/synthetic`, `/compact` and `/command`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use escape_store::{Delivery, NewInbox};
use escape_types::{ApiError, CompactionCommandArgs, CompactionLevel, MessageId, now_millis};
use serde_json::{Map, Value, json};

use super::bodies::{CompactBody, PromptBody, SyntheticBody};
use super::{notify, publish_enqueued};
use crate::AppState;
use crate::data::{delivery_from_wire, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;

mod command;
mod slash;

pub use command::command;

use slash::{
    ParsedFlagSlash, apply_foreman_flag, apply_heavy_flag, apply_root_tools_flag,
    apply_subagent_mode, parse_flag_slash_command,
};

/// `POST /api/session/:sid/prompt`
pub async fn prompt(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<PromptBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    if body.text.trim().is_empty() {
        return Err(ApiError::new(400, "BadRequestError", "text must not be empty").into());
    }
    // Unified `/compact`, `/compaction`, `/compress` slash invocations (plus
    // optional grade `1..=4|light|standard|deep|full` and focus note): the text
    // never reaches the model as a user message and admits one compaction row.
    if let Some(args) = CompactionLevel::parse_slash_invocation(&body.text) {
        let item = admit_compaction(&state, &session_id, body.id, body.delivery, args).await?;
        return Ok(Json(json!({ "data": item })));
    }
    if let Some(parsed) = parse_flag_slash_command(&body.text) {
        let rest = match parsed {
            ParsedFlagSlash::Mode {
                mode,
                depth_override,
                remainder,
            } => {
                apply_subagent_mode(&state, &session_id, mode, depth_override).await?;
                remainder
            }
            ParsedFlagSlash::Heavy { action, remainder } => {
                apply_heavy_flag(&state, &session_id, action).await?;
                remainder
            }
            ParsedFlagSlash::Foreman { action, remainder } => {
                apply_foreman_flag(&state, &session_id, action).await?;
                remainder
            }
            ParsedFlagSlash::RootTools { action, remainder } => {
                apply_root_tools_flag(&state, &session_id, action).await?;
                remainder
            }
        };
        if rest.is_empty() {
            let id = body
                .id
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| MessageId::new().into_inner());
            let delivery = delivery_from_wire(body.delivery.as_deref())?;
            return Ok(Json(json!({
                "data": {
                    "id": id,
                    "sessionID": session_id,
                    "time": { "created": now_millis() },
                    "type": "user",
                    "payload": { "text": body.text },
                    "delivery": delivery,
                }
            })));
        }
        let extra = build_prompt_extra(body.files, body.agents, body.skills, body.metadata);
        let item = admit(
            &state,
            &session_id,
            body.id,
            rest.to_owned(),
            extra,
            body.delivery,
        )
        .await?;
        return Ok(Json(json!({ "data": item })));
    }
    let extra = build_prompt_extra(body.files, body.agents, body.skills, body.metadata);
    let item = admit(
        &state,
        &session_id,
        body.id,
        body.text,
        extra,
        body.delivery,
    )
    .await?;
    Ok(Json(json!({ "data": item })))
}

/// Normalizes incoming prompt file attachments into canonical `PromptFileAttachment` objects.
///
/// Converts client `PromptInput.FileAttachment` records carrying a `uri` (such as inline
/// data URLs like `data:image/png;base64,...` or external URIs) into the stored representation
/// with `data`, `mime`, and `source` (`{ type: "inline" }` or `{ type: "uri", uri }`).
fn normalize_prompt_files(files: Vec<Value>) -> Vec<Value> {
    files
        .into_iter()
        .map(|val| {
            if let Value::Object(mut map) = val {
                if map.contains_key("data")
                    && map.contains_key("mime")
                    && map.contains_key("source")
                {
                    return Value::Object(map);
                }

                let name = map
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let uri = map
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();

                if uri.starts_with("data:") {
                    let (header, data_part) = uri.split_once(',').unwrap_or(("", &uri));
                    let header_rest = header.strip_prefix("data:").unwrap_or(header);
                    let mut mime_candidate = header_rest
                        .split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    if mime_candidate.is_empty() {
                        if let Some(ref n) = name {
                            mime_candidate =
                                mime_guess::from_path(n).first_or_octet_stream().to_string();
                        } else {
                            "application/octet-stream".clone_into(&mut mime_candidate);
                        }
                    }
                    map.remove("uri");
                    map.insert("data".to_owned(), Value::String(data_part.to_owned()));
                    map.insert("mime".to_owned(), Value::String(mime_candidate));
                    map.insert("source".to_owned(), json!({ "type": "inline" }));
                    return Value::Object(map);
                }

                if !uri.is_empty() {
                    let mime = map.get("mime").and_then(Value::as_str).map_or_else(
                        || {
                            if let Some(ref n) = name {
                                mime_guess::from_path(n).first_or_octet_stream().to_string()
                            } else {
                                mime_guess::from_path(&uri)
                                    .first_or_octet_stream()
                                    .to_string()
                            }
                        },
                        ToOwned::to_owned,
                    );
                    let data = map
                        .get("data")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    map.remove("uri");
                    map.insert("data".to_owned(), Value::String(data));
                    map.insert("mime".to_owned(), Value::String(mime));
                    map.insert("source".to_owned(), json!({ "type": "uri", "uri": uri }));
                    return Value::Object(map);
                }

                if map.contains_key("data") {
                    if !map.contains_key("mime") {
                        let mime = if let Some(ref n) = name {
                            mime_guess::from_path(n).first_or_octet_stream().to_string()
                        } else {
                            "application/octet-stream".to_owned()
                        };
                        map.insert("mime".to_owned(), Value::String(mime));
                    }
                    if !map.contains_key("source") {
                        map.insert("source".to_owned(), json!({ "type": "inline" }));
                    }
                    return Value::Object(map);
                }

                Value::Object(map)
            } else {
                val
            }
        })
        .collect()
}

/// Durably admit one user prompt, then wake the runtime.
///
/// Only `steer` input is materialised as a message here: the running turn reads
/// the transcript from the store at its next step, so the row must already be
/// durable before `notify`. `queue` input is only written to the inbox; the
/// runtime promotes that row when the current turn settles, which is what keeps
/// a queued prompt invisible to the turn that was already running.
///
/// Ordering for both modes is store → event → notify.
pub(super) async fn admit(
    state: &AppState,
    session_id: &str,
    id: Option<String>,
    text: String,
    extra: Map<String, Value>,
    delivery: Option<String>,
) -> Result<Value, ErrorResponse> {
    let store = require_store(state)?;
    store
        .get_session(session_id)
        .await?
        .ok_or_else(|| session_not_found(session_id))?;

    let delivery = delivery_from_wire(delivery.as_deref())?;
    let id = id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| MessageId::new().into_inner());
    if store.get_message(session_id, &id).await?.is_some() {
        return Err(ApiError::conflict(format!(
            "Prompt message ID conflicts with an existing durable record: {id}"
        ))
        .into());
    }

    let mut payload = Map::new();
    let reopen_text = text.clone();
    payload.insert("text".to_owned(), Value::String(text));
    payload.extend(extra);
    let payload = Value::Object(payload);

    // A `steer` prompt is materialised immediately because the running turn
    // reads the transcript at its next step; the inbox row and the message row
    // are committed in one transaction (`enqueue_steer`), so there is no window
    // in which a caller is told the prompt failed while an executable inbox row
    // survives. `queue` rows stay inbox-only and the runtime promotes them when
    // the current turn settles; writing the message here would leak the text
    // into the running turn's next request and run the prompt twice.
    let item = if delivery == Delivery::Steer {
        store
            .enqueue_steer(NewInbox {
                id: id.clone(),
                session_id: session_id.to_owned(),
                kind: "user".to_owned(),
                payload,
                delivery,
            })
            .await?
    } else {
        store
            .enqueue(NewInbox {
                id: id.clone(),
                session_id: session_id.to_owned(),
                kind: "user".to_owned(),
                payload,
                delivery,
            })
            .await?
    };

    if let Some(runtime) = state.runtime() {
        runtime
            .prepare_goal_for_user_prompt(session_id, &reopen_text)
            .await;
    }
    publish_enqueued(state, session_id, &id, &item).await?;
    notify(state, session_id).await?;
    Ok(item)
}

/// `POST /api/session/:sid/synthetic`
pub async fn synthetic(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<SyntheticBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    if body.text.trim().is_empty() {
        return Err(ApiError::new(400, "BadRequestError", "text must not be empty").into());
    }
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;

    let delivery = delivery_from_wire(body.delivery.as_deref())?;
    let id = body
        .id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| MessageId::new().into_inner());
    if store.get_message(&session_id, &id).await?.is_some() {
        return Err(ApiError::conflict(format!(
            "Synthetic message ID conflicts with an existing durable record: {id}"
        ))
        .into());
    }

    let mut payload = Map::new();
    payload.insert("text".to_owned(), Value::String(body.text));
    if let Some(description) = body.description {
        payload.insert("description".to_owned(), Value::String(description));
    }
    if let Some(metadata) = body.metadata {
        payload.insert("metadata".to_owned(), Value::Object(metadata));
    }

    // Synthetic input is never materialised here, whatever its delivery: the
    // runtime promotes the inbox row (mid-turn for `steer`, at settle for
    // `queue`), so a queued row cannot leak into the running turn.
    let item = store
        .enqueue(NewInbox {
            id: id.clone(),
            session_id: session_id.clone(),
            kind: "synthetic".to_owned(),
            payload: Value::Object(payload),
            delivery,
        })
        .await?;
    if let Some(runtime) = state.runtime() {
        runtime.cancel_session_retry(&session_id).await;
    }
    publish_enqueued(&state, &session_id, &id, &item).await?;
    notify(&state, &session_id).await?;
    Ok(Json(json!({ "data": item })))
}

/// Admit one `compaction` inbox row and wake the runtime.
///
/// Shared by `POST /compact`, `POST /command` (`compact` / `compaction` /
/// `compress`) and the raw slash prompt aliases, so every entry point drives the
/// exact same graded compaction pipeline and coalesces cleanly.
pub(super) async fn admit_compaction(
    state: &AppState,
    session_id: &str,
    id: Option<String>,
    delivery: Option<String>,
    args: CompactionCommandArgs,
) -> Result<Value, ErrorResponse> {
    let store = require_store(state)?;
    store
        .get_session(session_id)
        .await?
        .ok_or_else(|| session_not_found(session_id))?;

    let delivery = delivery_from_wire(delivery.as_deref())?;
    let mut extra_payload = Map::new();
    if args.explicit_level || args.level != CompactionLevel::Standard {
        extra_payload.insert("level".to_owned(), json!(args.level.as_str()));
    }
    if let Some(note) = args
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_payload.insert("note".to_owned(), json!(note));
    }

    // Coalescing: admission is idempotent per session while a `compaction` row
    // is pending. Minting a second id would stack identical queued rows and a
    // second `session.inbox.enqueued`, and the runtime consumes the row before
    // it runs, so `/compact` + `/compaction` + `/compress` still execute one
    // compaction while merging any upgraded delivery, explicit grade, or note.
    let pending = store
        .list_inbox(session_id)
        .await?
        .into_iter()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("compaction"));
    if let Some(mut existing) = pending {
        if let Some(existing_id) = existing
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            if delivery == Delivery::Steer
                && existing.get("delivery").and_then(Value::as_str) != Some("steer")
            {
                store
                    .set_delivery(session_id, &existing_id, Delivery::Steer)
                    .await?;
                existing["delivery"] = json!("steer");
            }
            if !extra_payload.is_empty() {
                let mut merged_payload = existing
                    .get("payload")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (k, v) in extra_payload {
                    merged_payload.insert(k, v);
                }
                let updated = Value::Object(merged_payload);
                store
                    .update_inbox_payload(session_id, &existing_id, &updated)
                    .await?;
                existing["payload"] = updated;
            }
        }
        notify(state, session_id).await?;
        existing["coalesced"] = json!(true);
        return Ok(existing);
    }
    let id = id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| MessageId::new().into_inner());
    let item = store
        .enqueue(NewInbox {
            id: id.clone(),
            session_id: session_id.to_owned(),
            kind: "compaction".to_owned(),
            payload: Value::Object(extra_payload),
            delivery,
        })
        .await?;
    publish_enqueued(state, session_id, &id, &item).await?;
    notify(state, session_id).await?;
    let mut item = item;
    // Always present so a client can branch on one field instead of on a
    // missing one; the inbox row itself is unchanged.
    item["coalesced"] = json!(false);
    Ok(item)
}

/// `POST /api/session/:sid/compact`
pub async fn compact(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<CompactBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let (level, explicit_level) = match body.level {
        None | Some(Value::Null) => (CompactionLevel::Standard, false),
        Some(value) => match CompactionLevel::parse_value(&value) {
            Some(level) => (level, true),
            None => {
                return Err(ApiError::new(
                    400,
                    "BadRequestError",
                    format!(
                        "invalid compaction level {value}: expected 1..=4 or light|standard|deep|full"
                    ),
                )
                .into());
            }
        },
    };
    let args = CompactionCommandArgs {
        level,
        explicit_level,
        note: body
            .note
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty()),
    };
    let item = admit_compaction(&state, &session_id, body.id, body.delivery, args).await?;
    Ok(Json(json!({ "data": item })))
}

pub(super) fn build_prompt_extra(
    files: Option<Vec<Value>>,
    agents: Option<Vec<Value>>,
    skills: Option<Vec<Value>>,
    metadata: Option<Map<String, Value>>,
) -> Map<String, Value> {
    let mut extra = Map::new();
    if let Some(files) = files {
        extra.insert(
            "files".to_owned(),
            Value::Array(normalize_prompt_files(files)),
        );
    }
    if let Some(agents) = agents {
        extra.insert("agents".to_owned(), Value::Array(agents));
    }
    if let Some(skills) = skills {
        extra.insert("skills".to_owned(), Value::Array(skills));
    }
    if let Some(metadata) = metadata {
        extra.insert("metadata".to_owned(), Value::Object(metadata));
    }
    extra
}

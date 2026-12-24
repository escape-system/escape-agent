//! Prompt admission: `/prompt`, `/synthetic`, `/compact` and `/command`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use escape_store::{Delivery, NewInbox, StoreError};
use escape_types::{
    ApiError, CompactionCommandArgs, CompactionLevel, EventPayload, MessageId, SessionId,
    SessionInboxDeliveryChanged, now_millis,
};
use serde_json::{Map, Value, json};

use super::bodies::{CompactBody, PromptBody, SyntheticBody};
use super::{notify, publish_enqueued};
use crate::AppState;
use crate::data::events::publish_durable;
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
        let extra = build_prompt_extra(body.files, body.agents, body.skills, body.metadata)?;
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
    let extra = build_prompt_extra(body.files, body.agents, body.skills, body.metadata)?;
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

/// Maximum decoded size for one inline media prompt attachment (10 MiB).
const MAX_INLINE_MEDIA_BYTES: usize = 10 * 1024 * 1024;
/// Upper bound on non-whitespace base64 characters for [`MAX_INLINE_MEDIA_BYTES`].
const MAX_INLINE_MEDIA_B64_LEN: usize = MAX_INLINE_MEDIA_BYTES.div_ceil(3) * 4;

fn is_data_url(raw: &str) -> bool {
    let trimmed = raw.trim_start();
    trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("data:")
}

/// Returns `true` when the payload (after skipping well-formed `data:...;base64,`
/// prefixes) contains more non-whitespace characters than [`MAX_INLINE_MEDIA_BYTES`]
/// can encode. Malformed `data:` prefixes return `false` so
/// `escape_llm::normalize_base64_media` reports a `400 InvalidRequestError`.
fn raw_payload_exceeds_cap(raw: &str) -> bool {
    let mut current = raw.trim();
    loop {
        if current.len() >= 5 && current[..5].eq_ignore_ascii_case("data:") {
            let Some((prefix, rest)) = current.split_once(',') else {
                return false;
            };
            let meta = prefix[5..].trim();
            if meta.len() < 7 || !meta[meta.len() - 7..].eq_ignore_ascii_case(";base64") {
                return false;
            }
            current = rest.trim();
        } else {
            break;
        }
    }
    let mut count = 0usize;
    for ch in current.chars() {
        if !ch.is_ascii_whitespace() {
            count += 1;
            if count > MAX_INLINE_MEDIA_B64_LEN {
                return true;
            }
        }
    }
    false
}

fn decoded_b64_len(canonical: &str) -> usize {
    let pad = canonical
        .bytes()
        .rev()
        .take(2)
        .filter(|&b| b == b'=')
        .count();
    (canonical.len() / 4) * 3 - pad
}

fn payload_too_large_error() -> ApiError {
    ApiError::new(
        413,
        "PayloadTooLargeError",
        format!(
            "inline media attachment exceeds the {} MiB decoded size limit",
            MAX_INLINE_MEDIA_BYTES / (1024 * 1024)
        ),
    )
}

fn normalize_inline_media(
    declared_mime: &str,
    raw_data: &str,
    name: Option<&str>,
) -> Result<(String, String), ApiError> {
    if raw_payload_exceeds_cap(raw_data) {
        return Err(payload_too_large_error());
    }
    let (canonical_mime, clean_data) =
        escape_llm::normalize_base64_media(declared_mime, raw_data, name).map_err(|reason| {
            ApiError::new(
                400,
                "InvalidRequestError",
                format!("invalid inline media attachment: {reason}"),
            )
        })?;
    if decoded_b64_len(&clean_data) > MAX_INLINE_MEDIA_BYTES {
        return Err(payload_too_large_error());
    }
    Ok((canonical_mime, clean_data))
}

fn guess_mime(name: Option<&str>, fallback_path: Option<&str>) -> String {
    if let Some(name) = name {
        return mime_guess::from_path(name)
            .first_or_octet_stream()
            .to_string();
    }
    if let Some(path) = fallback_path {
        return mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string();
    }
    "application/octet-stream".to_owned()
}

/// Normalizes and validates incoming prompt file attachments into canonical
/// `PromptFileAttachment` objects.
///
/// Converts client `PromptInput.FileAttachment` records carrying a `uri` (such as inline
/// data URLs like `data:image/png;base64,...` or external URIs) into the stored representation
/// with `data`, `mime`, and `source` (`{ type: "inline" }` or `{ type: "uri", uri }`).
/// Already-shaped objects are still validated and normalized via
/// `escape_llm::normalize_base64_media` whenever they carry inline bytes or a `data:` URI;
/// only genuinely empty external URI references (`source.type == "uri"`, non-`data:` URI,
/// empty `data`) pass through untouched.
fn normalize_prompt_files(files: Vec<Value>) -> Result<Vec<Value>, ApiError> {
    files.into_iter().map(normalize_prompt_file).collect()
}

fn data_must_be_string_error() -> ApiError {
    ApiError::new(
        400,
        "InvalidRequestError",
        "invalid inline media attachment: data must be a string",
    )
}

fn declared_mime_for_inline(
    map: &Map<String, Value>,
    raw_data: &str,
    name: Option<&str>,
    fallback_path: Option<&str>,
) -> String {
    map.get("mime").and_then(Value::as_str).map_or_else(
        || {
            if is_data_url(raw_data) {
                String::new()
            } else {
                guess_mime(name, fallback_path)
            }
        },
        ToOwned::to_owned,
    )
}

fn normalize_prompt_file(val: Value) -> Result<Value, ApiError> {
    let Value::Object(mut map) = val else {
        return Ok(val);
    };
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let uri = map
        .get("uri")
        .and_then(Value::as_str)
        .map_or("", str::trim)
        .to_owned();

    if is_data_url(&uri) {
        let declared_mime = map
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let (canonical_mime, clean_data) =
            normalize_inline_media(&declared_mime, &uri, name.as_deref())?;
        map.remove("uri");
        map.insert("data".to_owned(), Value::String(clean_data));
        map.insert("mime".to_owned(), Value::String(canonical_mime));
        map.insert("source".to_owned(), json!({ "type": "inline" }));
        return Ok(Value::Object(map));
    }

    if map.contains_key("data") && map.contains_key("mime") && map.contains_key("source") {
        return normalize_shaped_prompt_file(map, name.as_deref());
    }

    if !uri.is_empty() {
        let raw_data = map.get("data").and_then(Value::as_str);
        if let Some(data_str) = raw_data
            && !data_str.trim().is_empty()
            && (is_data_url(data_str) || data_str.trim() != uri)
        {
            let declared_mime =
                declared_mime_for_inline(&map, data_str, name.as_deref(), Some(&uri));
            let (canonical_mime, clean_data) =
                normalize_inline_media(&declared_mime, data_str, name.as_deref())?;
            map.remove("uri");
            map.insert("data".to_owned(), Value::String(clean_data));
            map.insert("mime".to_owned(), Value::String(canonical_mime));
            map.insert("source".to_owned(), json!({ "type": "inline" }));
            return Ok(Value::Object(map));
        }
        let mime = map.get("mime").and_then(Value::as_str).map_or_else(
            || guess_mime(name.as_deref(), Some(&uri)),
            ToOwned::to_owned,
        );
        map.remove("uri");
        map.insert("data".to_owned(), Value::String(String::new()));
        map.insert("mime".to_owned(), Value::String(mime));
        map.insert("source".to_owned(), json!({ "type": "uri", "uri": uri }));
        return Ok(Value::Object(map));
    }

    if map.contains_key("data") {
        let Some(raw_data) = map.get("data").and_then(Value::as_str) else {
            return Err(data_must_be_string_error());
        };
        let declared_mime = declared_mime_for_inline(&map, raw_data, name.as_deref(), None);
        let (canonical_mime, clean_data) =
            normalize_inline_media(&declared_mime, raw_data, name.as_deref())?;
        map.insert("data".to_owned(), Value::String(clean_data));
        map.insert("mime".to_owned(), Value::String(canonical_mime));
        if !map.contains_key("source") {
            map.insert("source".to_owned(), json!({ "type": "inline" }));
        }
        return Ok(Value::Object(map));
    }

    Ok(Value::Object(map))
}

fn normalize_shaped_prompt_file(
    mut map: Map<String, Value>,
    name: Option<&str>,
) -> Result<Value, ApiError> {
    let declared_mime = map
        .get("mime")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let source_type = map
        .get("source")
        .and_then(|source| source.get("type"))
        .and_then(Value::as_str);
    let source_uri = map
        .get("source")
        .and_then(|source| source.get("uri"))
        .and_then(Value::as_str)
        .map(str::trim);
    let data_str = map.get("data").and_then(Value::as_str);

    if source_type == Some("uri") {
        if let Some(ext_uri) = source_uri
            && is_data_url(ext_uri)
        {
            let raw = data_str
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(ext_uri)
                .to_owned();
            let (canonical_mime, clean_data) = normalize_inline_media(&declared_mime, &raw, name)?;
            map.insert("data".to_owned(), Value::String(clean_data));
            map.insert("mime".to_owned(), Value::String(canonical_mime));
            map.insert("source".to_owned(), json!({ "type": "inline" }));
            return Ok(Value::Object(map));
        }
        let Some(raw_data) = data_str else {
            return Err(data_must_be_string_error());
        };
        let trimmed = raw_data.trim();
        if trimmed.is_empty()
            || (!is_data_url(trimmed) && source_uri.is_some_and(|ext| trimmed == ext))
        {
            return Ok(Value::Object(map));
        }
        let (canonical_mime, clean_data) = normalize_inline_media(&declared_mime, raw_data, name)?;
        map.insert("data".to_owned(), Value::String(clean_data));
        map.insert("mime".to_owned(), Value::String(canonical_mime));
        map.insert("source".to_owned(), json!({ "type": "inline" }));
        return Ok(Value::Object(map));
    }

    let Some(raw_data) = data_str else {
        return Err(data_must_be_string_error());
    };
    let (canonical_mime, clean_data) = normalize_inline_media(&declared_mime, raw_data, name)?;
    map.insert("data".to_owned(), Value::String(clean_data));
    map.insert("mime".to_owned(), Value::String(canonical_mime));
    Ok(Value::Object(map))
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

    let pub_res = publish_enqueued(state, session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after prompt commit; still notifying runtime"
        );
    }
    if let Some(runtime) = state.runtime() {
        runtime
            .prepare_goal_for_user_prompt(session_id, &reopen_text)
            .await;
    }
    let notify_res = notify(state, session_id).await;
    pub_res?;
    notify_res?;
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
    let pub_res = publish_enqueued(&state, &session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after synthetic commit; still notifying runtime"
        );
    }
    if let Some(runtime) = state.runtime() {
        runtime.cancel_session_retry(&session_id).await;
    }
    let notify_res = notify(&state, &session_id).await;
    pub_res?;
    notify_res?;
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
    // If the actor consumed the pending row mid-coalesce (`NotFound`), fall
    // through and enqueue a fresh compaction row instead of failing the call.
    let pending = store
        .list_inbox(session_id)
        .await?
        .into_iter()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("compaction"));
    if let Some(existing) = pending
        && let Some(coalesced) =
            try_coalesce_compaction(state, store, session_id, existing, delivery, &extra_payload)
                .await?
    {
        return Ok(coalesced);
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
    let pub_res = publish_enqueued(state, session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after compaction commit; still notifying runtime"
        );
    }
    let notify_res = notify(state, session_id).await;
    pub_res?;
    notify_res?;
    let mut item = item;
    // Always present so a client can branch on one field instead of on a
    // missing one; the inbox row itself is unchanged.
    item["coalesced"] = json!(false);
    Ok(item)
}

async fn try_coalesce_compaction(
    state: &AppState,
    store: &escape_store::Store,
    session_id: &str,
    mut existing: Value,
    delivery: Delivery,
    extra_payload: &Map<String, Value>,
) -> Result<Option<Value>, ErrorResponse> {
    let mut upgraded_delivery = None;
    if let Some(existing_id) = existing
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        if delivery == Delivery::Steer
            && existing.get("delivery").and_then(Value::as_str) != Some("steer")
        {
            match store
                .set_delivery(session_id, &existing_id, Delivery::Steer)
                .await
            {
                Ok(()) => {
                    existing["delivery"] = json!("steer");
                    upgraded_delivery = Some(existing_id.clone());
                }
                Err(StoreError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
        if !extra_payload.is_empty() {
            let mut merged_payload = existing
                .get("payload")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (k, v) in extra_payload {
                merged_payload.insert(k.clone(), v.clone());
            }
            let updated = Value::Object(merged_payload);
            match store
                .update_inbox_payload(session_id, &existing_id, &updated)
                .await
            {
                Ok(()) => existing["payload"] = updated,
                Err(StoreError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
    }
    let pub_res = if let Some(existing_id) = upgraded_delivery {
        let payload = SessionInboxDeliveryChanged {
            session_id: SessionId::from_wire(session_id),
            inbox_id: MessageId::from_wire(&existing_id),
            delivery: escape_types::Delivery::Steer,
        };
        let res = publish_durable(
            state,
            session_id,
            SessionInboxDeliveryChanged::TYPE,
            payload.data(),
            SessionInboxDeliveryChanged::VERSION,
        )
        .await;
        if res.is_err() {
            tracing::error!(
                session = %session_id,
                inbox_id = %existing_id,
                "failed to publish session.inbox.delivery.changed during compaction coalesce; still notifying runtime"
            );
        }
        res.map(|_| ())
    } else {
        Ok(())
    };
    let notify_res = notify(state, session_id).await;
    pub_res?;
    notify_res?;
    existing["coalesced"] = json!(true);
    Ok(Some(existing))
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
) -> Result<Map<String, Value>, ErrorResponse> {
    let mut extra = Map::new();
    if let Some(files) = files {
        extra.insert(
            "files".to_owned(),
            Value::Array(normalize_prompt_files(files)?),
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
    Ok(extra)
}

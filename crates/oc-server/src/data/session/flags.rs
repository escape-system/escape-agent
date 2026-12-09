//! Session execution flags endpoints (`GET/PUT /api/session/{sid}/flags`)
//! and shared application helper for `/complex`, `/basic`, and `/heavy`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use oc_config::{SessionFlags, SessionFlagsPatch};
use oc_store::{NewMessage, SessionPatch};
use oc_types::{MessageId, now_millis};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::events::publish_durable;
use crate::data::{require_config, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;

/// Wire body accepted by `PUT /api/session/{sid}/flags`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FlagsBody {
    #[serde(default)]
    pub complex: Option<oc_config::ComplexFlagPatch>,
    #[serde(default)]
    pub heavy: Option<oc_config::HeavyFlagPatch>,
}

impl From<FlagsBody> for SessionFlagsPatch {
    fn from(body: FlagsBody) -> Self {
        Self {
            complex: body.complex,
            heavy: body.heavy,
        }
    }
}

/// Shape returned by `GET` and `PUT` `/api/session/{sid}/flags`.
pub(super) fn flags_envelope(flags: SessionFlags) -> Value {
    let norm = flags.normalized();
    json!({
        "flags": norm,
        "effective": {
            "maxDepth": norm.complex.effective_max_depth(),
            "maxChildren": norm.complex.effective_max_children().unwrap_or(8),
            "restrictsRootTools": norm.complex.restricts_root_tools() && !norm.heavy.primary,
            "heavySubagent": norm.heavy.enabled,
            "heavyPrimary": norm.heavy.primary,
        }
    })
}

/// Resolve current [`SessionFlags`] for a stored session (combining config,
/// root session metadata, and session metadata).
pub(super) async fn resolve_session_flags(
    state: &AppState,
    session_id: &str,
) -> Result<(Value, SessionFlags), ErrorResponse> {
    let store = require_store(state)?;
    let config = require_config(state)?;
    let session = store
        .get_session(session_id)
        .await?
        .ok_or_else(|| session_not_found(session_id))?;
    let root_id = store
        .session_node(session_id)
        .await?
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);
    let mut flags = SessionFlags::from_config(config.merged());
    if root_id != session_id
        && let Some(root_session) = store.get_session(&root_id).await?
        && let Some(meta) = root_session.get("metadata")
    {
        flags.apply_metadata(meta);
    }
    if let Some(meta) = session.get("metadata") {
        flags.apply_metadata(meta);
    }
    Ok((session, flags.normalized()))
}

/// Apply resolved [`SessionFlags`] onto the session and root session metadata,
/// append a system notice, and publish durable SSE updates.
pub(super) async fn persist_session_flags(
    state: &AppState,
    session_id: &str,
    session: &Value,
    flags: SessionFlags,
    notice: String,
    description: String,
) -> Result<SessionFlags, ErrorResponse> {
    let store = require_store(state)?;
    let norm = flags.normalized();
    let root_id = store
        .session_node(session_id)
        .await?
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);

    let mut targets = vec![session_id.to_owned()];
    if root_id != session_id {
        targets.push(root_id);
    }
    for target_id in targets {
        let current = if target_id == session_id {
            Some(session.clone())
        } else {
            store.get_session(&target_id).await?
        };
        let mut metadata: Map<String, Value> = current
            .as_ref()
            .and_then(|value| value.get("metadata"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        norm.write_metadata(&mut metadata);
        store
            .patch_session(
                &target_id,
                SessionPatch {
                    metadata: Some(Value::Object(metadata.clone())),
                    ..SessionPatch::default()
                },
            )
            .await?;
        publish_durable(
            state,
            &target_id,
            "session.metadata.updated",
            json!({
                "sessionID": target_id,
                "metadata": metadata,
            }),
            1,
        )
        .await?;
    }

    let now = now_millis();
    store
        .append_message(NewMessage {
            id: MessageId::new().into_inner(),
            session_id: session_id.to_owned(),
            kind: "system".to_owned(),
            data: json!({
                "text": notice,
                "description": description,
                "time": { "created": now },
            }),
            time_created: now,
        })
        .await?;
    let subagent_mode = if norm.complex.enabled {
        "complex"
    } else {
        "basic"
    };
    publish_durable(
        state,
        session_id,
        "session.flags.updated",
        json!({
            "sessionID": session_id,
            "flags": norm,
        }),
        1,
    )
    .await?;
    publish_durable(
        state,
        session_id,
        "session.instructions.updated",
        json!({
            "sessionID": session_id,
            "delta": { "subagentMode": subagent_mode, "flags": json!(norm).to_string() },
            "text": notice,
        }),
        2,
    )
    .await?;
    Ok(norm)
}

/// Summarize flag changes cleanly for system notices.
pub(super) fn describe_flags(flags: SessionFlags) -> String {
    let max_depth = flags.complex.effective_max_depth();
    let complex_part = if flags.complex.enabled {
        format!("Complex L{} (max_depth = {max_depth})", flags.complex.level)
    } else if max_depth > 1 {
        format!("Basic (custom max_depth = {max_depth})")
    } else {
        "Basic (max_depth = 1)".to_owned()
    };
    let heavy_sub = if flags.heavy.enabled { "on" } else { "off" };
    let heavy_pri = if flags.heavy.primary { "on" } else { "off" };
    format!(
        "Execution flags updated: {complex_part}; Heavy subagent: {heavy_sub}; Heavy main: {heavy_pri}."
    )
}

/// `GET /api/session/:sid/flags`
pub async fn get_flags(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let (_, flags) = resolve_session_flags(&state, &session_id).await?;
    Ok(Json(json!({ "data": flags_envelope(flags) })))
}

/// `PUT /api/session/:sid/flags`
pub async fn put_flags(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<FlagsBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let (session, mut flags) = resolve_session_flags(&state, &session_id).await?;
    let patch: SessionFlagsPatch = body.into();
    flags.apply_patch(&patch);
    let notice = describe_flags(flags);
    let updated = persist_session_flags(
        &state,
        &session_id,
        &session,
        flags,
        notice,
        "Instructions updated: execution flags".to_owned(),
    )
    .await?;
    Ok(Json(json!({ "data": flags_envelope(updated) })))
}

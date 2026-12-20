//! Session execution flags endpoints (`GET/PUT /api/session/{sid}/flags`)
//! and shared application helper for `/complex`, `/basic`, `/heavy`,
//! `/foreman`, and `/roottools`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use escape_config::{RootToolsMode, SessionFlags, SessionFlagsPatch};
use escape_store::{NewMessage, SessionPatch};
use escape_types::{MessageId, now_millis};
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::events::publish_durable;
use crate::data::{require_config, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;

/// Wire body accepted by `PUT /api/session/{sid}/flags`.
pub type FlagsBody = SessionFlagsPatch;

/// Shape returned by `GET` and `PUT` `/api/session/{sid}/flags`.
pub(super) fn flags_envelope(flags: SessionFlags) -> Value {
    let norm = flags.normalized();
    let root_tools = norm.effective_root_tools();
    let root_tools_source = if norm.root_tools.is_some() {
        "manual"
    } else {
        "auto"
    };
    let foreman_enabled = norm.effective_foreman_enabled();
    let foreman_source = if norm.foreman.enabled.is_some() {
        "manual"
    } else {
        "auto"
    };
    json!({
        "flags": norm,
        "effective": {
            "maxDepth": norm.complex.effective_max_depth(),
            "maxChildren": norm.complex.effective_max_children().unwrap_or(8),
            "rootTools": root_tools.as_str(),
            "rootToolsSource": root_tools_source,
            "restrictsRootTools": root_tools.restricts_mutations(),
            "restrictsAllDirectTools": root_tools.restricts_all_direct(),
            "foremanEnabled": foreman_enabled,
            "foremanSource": foreman_source,
            "heavySubagent": norm.heavy.enabled,
            "heavyPrimary": norm.heavy.primary,
            "heavyPrimaryEffective": norm.heavy.primary && root_tools != RootToolsMode::Orchestrator,
            "organizerAllowed": norm.complex.allows_organizer(),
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
    let mut flags = SessionFlags::from_config(&config.merged_arc());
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
    let config_flags = require_config(state)
        .map(|cfg| SessionFlags::from_config(&cfg.merged_arc()))
        .unwrap_or_default();
    let norm = flags.normalized();
    let root_id = store
        .session_node(session_id)
        .await?
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);

    let root_current = if root_id == session_id {
        Some(session.clone())
    } else {
        store.get_session(&root_id).await?
    };
    let mut root_metadata: Map<String, Value> = root_current
        .as_ref()
        .and_then(|value| value.get("metadata"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    norm.write_metadata(&mut root_metadata);
    apply_config_auto_markers(&mut root_metadata, norm, config_flags);
    store
        .patch_session(
            &root_id,
            SessionPatch {
                metadata: Some(Value::Object(root_metadata.clone())),
                ..SessionPatch::default()
            },
        )
        .await?;
    publish_durable(
        state,
        &root_id,
        "session.metadata.updated",
        json!({
            "sessionID": root_id,
            "metadata": root_metadata,
        }),
        1,
    )
    .await?;

    if root_id != session_id {
        clear_child_flag_override(state, store, session_id, session).await?;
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

/// Preserve explicit `null` reset to complexity-derived `auto` even when the
/// config document supplies a default `rootTools` or `foreman.enabled`.
fn apply_config_auto_markers(
    metadata: &mut Map<String, Value>,
    norm: SessionFlags,
    config_flags: SessionFlags,
) {
    let Some(flags_obj) = metadata.get_mut("flags").and_then(Value::as_object_mut) else {
        return;
    };
    if norm.root_tools.is_none() && config_flags.root_tools.is_some() {
        flags_obj.insert("rootTools".to_owned(), Value::String("auto".to_owned()));
    }
    if norm.foreman.enabled.is_none() && config_flags.foreman.enabled.is_some() {
        let foreman = flags_obj
            .entry("foreman".to_owned())
            .or_insert_with(|| json!({}));
        if let Some(foreman_obj) = foreman.as_object_mut() {
            foreman_obj.insert("enabled".to_owned(), Value::String("auto".to_owned()));
        }
    }
}

async fn clear_child_flag_override(
    state: &AppState,
    store: &escape_store::Store,
    session_id: &str,
    session: &Value,
) -> Result<(), ErrorResponse> {
    let mut child_metadata: Map<String, Value> = session
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let removed = child_metadata.remove("flags").is_some()
        | child_metadata.remove("subagentMode").is_some()
        | child_metadata.remove("maxDepth").is_some();
    if removed {
        store
            .patch_session(
                session_id,
                SessionPatch {
                    metadata: Some(Value::Object(child_metadata.clone())),
                    ..SessionPatch::default()
                },
            )
            .await?;
        publish_durable(
            state,
            session_id,
            "session.metadata.updated",
            json!({
                "sessionID": session_id,
                "metadata": child_metadata,
            }),
            1,
        )
        .await?;
    }
    Ok(())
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
    let root_tools = flags.effective_root_tools().as_str();
    let root_src = if flags.root_tools.is_some() {
        "manual"
    } else {
        "auto"
    };
    let foreman = if flags.effective_foreman_enabled() {
        "on"
    } else {
        "off"
    };
    let foreman_src = if flags.foreman.enabled.is_some() {
        "manual"
    } else {
        "auto"
    };
    format!(
        "Execution flags updated: {complex_part}; Root tools: {root_tools} ({root_src}); Foreman: {foreman} ({foreman_src}); Heavy subagent: {heavy_sub}; Heavy main: {heavy_pri}."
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
    let Json(patch) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let store = require_store(&state)?;
    let config = require_config(&state)?;
    let session = store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let root_id = store
        .session_node(&session_id)
        .await?
        .map_or_else(|| session_id.clone(), |node| node.root_id);
    // Apply the patch to `root_id`'s flags so updating via a non-root session
    // does not silently promote unrelated stale child-only overrides onto root.
    let mut flags = SessionFlags::from_config(&config.merged_arc());
    let root_session = if root_id == session_id {
        Some(session.clone())
    } else {
        store.get_session(&root_id).await?
    };
    if let Some(meta) = root_session.as_ref().and_then(|s| s.get("metadata")) {
        flags.apply_metadata(meta);
    }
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

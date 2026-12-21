//! `POST /api/session/{sid}/handoff`: summarizes the source session using its
//! exact model and thinking variant, persists structured `tree`-scoped context
//! boxes on the new session (carrying forward non-colliding source boxes), and
//! opens a fresh top-level session seeded with a compact handover + manifest.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use escape_runtime::{HandoffLevel, HandoffSummary, RuntimeError, sanitize_box_key};
use escape_store::{BoxQuery, NewMessage, NewSession, Store, WriteBox};
use escape_types::{ApiError, EventPayload, MessageId, ModelRef, SessionId, now_millis};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::events::publish_durable;
use crate::data::session::{created_event_data, project_session};
use crate::data::{require_store, runtime_unavailable, schema_error};
use crate::error::ErrorResponse;

use super::common::{non_null, require_session};

/// Ephemeral/tree-placement metadata keys that must NOT be copied onto a fresh
/// top-level handoff session (so a new ACP session starts cleanly and the new
/// chat is not mistakenly linked as a child or coordinator peer).
const STRIPPED_METADATA_KEYS: [&str; 4] = ["acpSessionID", "subagent", "coordinatorID", "peerID"];

/// Request body for `POST /api/session/{sid}/handoff`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffBody {
    /// Context density: `"low"` | `"mid"` | `"max"` (defaults to `"mid"`).
    #[serde(default)]
    level: Option<String>,
    /// Optional focus note passed to the summarizer.
    #[serde(default)]
    note: Option<String>,
    /// Optional active composer model (including `variant` / `credentialID`).
    #[serde(default)]
    model: Option<ModelRef>,
    /// Optional explicit title for the new session.
    #[serde(default)]
    title: Option<String>,
    /// Copy live `tree` and `session` boxes from the source session into the
    /// new session's `tree` scope (defaults to `true`).
    #[serde(default)]
    copy_existing_boxes: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct HandoffBoxRecord {
    key: String,
    title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    origin: &'static str,
    chars: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SkippedBoxRecord {
    key: String,
    reason: String,
}

fn map_handoff_runtime_error(error: RuntimeError) -> ErrorResponse {
    match error {
        RuntimeError::SessionNotFound(id) => {
            ApiError::not_found("SessionNotFoundError", format!("Session not found: {id}")).into()
        }
        RuntimeError::ModelUnavailable(message) => {
            ApiError::not_found("ModelNotFoundError", message).into()
        }
        RuntimeError::Config(message) => ApiError::new(400, "BadRequestError", message).into(),
        RuntimeError::Llm(escape_llm::LlmError::AllCooling { retry_after_ms, .. }) => {
            ApiError::new(429, "CooldownError", error.to_string())
                .with("retryAfterMs", json!(retry_after_ms))
                .into()
        }
        other => crate::data::runtime_error(other).into(),
    }
}

fn build_handoff_title(
    source_title: Option<&str>,
    explicit: Option<&str>,
    level: HandoffLevel,
) -> String {
    if let Some(title) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return title.to_owned();
    }
    let suffix = format!("({})", level.label());
    match source_title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(title) => {
            let trimmed = title.chars().take(120).collect::<String>();
            format!("{trimmed} — Handoff {suffix}")
        }
        None => format!("Handoff {suffix}"),
    }
}

fn build_handoff_metadata(
    source_metadata: Option<&Value>,
    from_session_id: &str,
    level: HandoffLevel,
    source_title: Option<&str>,
    created: i64,
) -> Value {
    let mut map = source_metadata
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for key in STRIPPED_METADATA_KEYS {
        map.remove(key);
    }
    let mut handoff = Map::new();
    handoff.insert("fromSessionID".to_owned(), json!(from_session_id));
    handoff.insert("level".to_owned(), json!(level.as_str()));
    handoff.insert("created".to_owned(), json!(created));
    if let Some(title) = source_title.map(str::trim).filter(|s| !s.is_empty()) {
        handoff.insert("sourceTitle".to_owned(), json!(title));
    }
    map.insert("handoff".to_owned(), Value::Object(handoff));
    Value::Object(map)
}

async fn list_source_portable_boxes(
    store: &Store,
    source_session_id: &str,
) -> Result<Vec<Value>, ErrorResponse> {
    let root_id = store
        .session_node(source_session_id)
        .await?
        .map_or_else(|| source_session_id.to_owned(), |node| node.root_id);
    let mut out = Vec::new();
    for scope in ["tree", "session"] {
        let mut cursor = None;
        loop {
            let page = store
                .list_boxes(BoxQuery {
                    project_id: None,
                    root_id: root_id.clone(),
                    scope: Some(scope.to_owned()),
                    session_id: (scope == "session").then(|| source_session_id.to_owned()),
                    kind: None,
                    prefix: None,
                    tag: None,
                    cursor,
                    include_expired: false,
                    limit: 200,
                })
                .await?;
            out.extend(page.items);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
    }
    Ok(out)
}

async fn write_one_box(
    store: &Store,
    new_session_id: &str,
    write: WriteBox,
    origin: &'static str,
    title: String,
    description: String,
    chars: usize,
) -> Result<HandoffBoxRecord, SkippedBoxRecord> {
    let key = write.key.clone();
    match store.write_box_scoped(write, false).await {
        Ok(_) => Ok(HandoffBoxRecord {
            key,
            title,
            description,
            origin,
            chars,
        }),
        Err(error) => {
            tracing::warn!(
                session = %new_session_id,
                box_key = %key,
                origin,
                %error,
                "skipped context box during handoff"
            );
            Err(SkippedBoxRecord {
                key,
                reason: error.to_string(),
            })
        }
    }
}

fn carried_box_request(
    row: &Value,
    new_session_id: &str,
    project_id: &str,
    used_keys: &BTreeSet<String>,
) -> Option<(WriteBox, String, String, usize)> {
    let key = sanitize_box_key(row.get("key")?.as_str()?);
    if used_keys.contains(&key) {
        return None;
    }
    let content = row.get("content")?.as_str()?;
    let title = row
        .get("title")
        .and_then(Value::as_str)
        .map_or_else(|| key.clone(), ToOwned::to_owned);
    let description = row
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let kind = row
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| matches!(*k, "stable" | "temporary"))
        .unwrap_or("stable")
        .to_owned();
    let tags = row
        .get("tags")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let chars = content.chars().count();
    let write = WriteBox {
        project_id: Some(project_id.to_owned()),
        root_id: new_session_id.to_owned(),
        owner_session: new_session_id.to_owned(),
        scope: Some("tree".to_owned()),
        key,
        title: Some(title.clone()),
        description: (!description.is_empty()).then_some(description.clone()),
        kind: Some(kind),
        tags: Some(tags),
        content: content.to_owned(),
        expected_revision: None,
    };
    Some((write, title, description, chars))
}

async fn persist_handoff_boxes(
    store: &Store,
    new_session_id: &str,
    project_id: &str,
    level: HandoffLevel,
    summarized: &HandoffSummary,
    source_boxes: &[Value],
) -> (Vec<HandoffBoxRecord>, Vec<SkippedBoxRecord>) {
    let mut written = Vec::new();
    let mut skipped = Vec::new();
    let mut used_keys = BTreeSet::new();

    for draft in &summarized.boxes {
        let key = sanitize_box_key(&draft.key);
        let write = WriteBox {
            project_id: Some(project_id.to_owned()),
            root_id: new_session_id.to_owned(),
            owner_session: new_session_id.to_owned(),
            scope: Some("tree".to_owned()),
            key: key.clone(),
            title: Some(draft.title.clone()),
            description: Some(draft.description.clone()),
            kind: Some("stable".to_owned()),
            tags: Some(vec!["handoff".to_owned(), level.as_str().to_owned()]),
            content: draft.content.clone(),
            expected_revision: None,
        };
        match write_one_box(
            store,
            new_session_id,
            write,
            "generated",
            draft.title.clone(),
            draft.description.clone(),
            draft.content.chars().count(),
        )
        .await
        {
            Ok(rec) => {
                used_keys.insert(rec.key.clone());
                written.push(rec);
            }
            Err(skip) => skipped.push(skip),
        }
    }

    for row in source_boxes {
        let Some((write, title, description, chars)) =
            carried_box_request(row, new_session_id, project_id, &used_keys)
        else {
            continue;
        };
        match write_one_box(
            store,
            new_session_id,
            write,
            "carried",
            title,
            description,
            chars,
        )
        .await
        {
            Ok(rec) => {
                used_keys.insert(rec.key.clone());
                written.push(rec);
            }
            Err(skip) => skipped.push(skip),
        }
    }

    (written, skipped)
}

fn format_handoff_summary(
    source_id: &str,
    source_title: Option<&str>,
    level: HandoffLevel,
    raw_summary: &str,
    boxes: &[HandoffBoxRecord],
    skipped: &[SkippedBoxRecord],
) -> String {
    let source_label = source_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || format!("`{source_id}`"),
            |title| format!("{title} (`{source_id}`)"),
        );
    let mut text = format!(
        "> **Session Handoff ({})** — from {source_label}\n\n{}",
        level.label(),
        raw_summary.trim()
    );
    if !boxes.is_empty() {
        text.push_str(
            "\n\n## Context Boxes (`scope=\"tree\"`)\n\
             Detailed context from the previous session is stored in this session's `tree` \
             context boxes (isolated from unrelated chats). Read needed sections with \
             `box_read(key=\"...\", scope=\"tree\")` and keep them current with `box_edit`:\n",
        );
        for item in boxes {
            let desc = if item.description.is_empty() {
                item.title.as_str()
            } else {
                item.description.as_str()
            };
            let _ = write!(
                text,
                "\n- `{}` — {} *({}, {} chars)*",
                item.key, desc, item.origin, item.chars
            );
        }
        text.push_str(
            "\n\n> Start by reading the boxes relevant to your next step via `box_read`.",
        );
    }
    if !skipped.is_empty() {
        text.push_str("\n\n## Skipped Boxes");
        for item in skipped {
            let _ = write!(text, "\n- `{}`: {}", item.key, item.reason);
        }
    }
    text
}

fn build_compaction_data(
    created: i64,
    session_id: &str,
    source_title: Option<&str>,
    level: HandoffLevel,
    summarized: &HandoffSummary,
    boxes: &[HandoffBoxRecord],
    skipped: &[SkippedBoxRecord],
) -> Value {
    let summary_text = format_handoff_summary(
        session_id,
        source_title,
        level,
        &summarized.summary,
        boxes,
        skipped,
    );
    let mut handoff_meta = Map::new();
    handoff_meta.insert("fromSessionID".to_owned(), json!(session_id));
    handoff_meta.insert("level".to_owned(), json!(level.as_str()));
    if let Some(title) = source_title.map(str::trim).filter(|s| !s.is_empty()) {
        handoff_meta.insert("sourceTitle".to_owned(), json!(title));
    }
    if !boxes.is_empty() {
        handoff_meta.insert("boxes".to_owned(), json!(boxes));
    }
    let mut data = json!({
        "time": { "created": created },
        "status": "completed",
        "reason": "manual",
        "trigger": "manual",
        "level": level.compaction_level().as_str(),
        "model": summarized.model,
        "summary": summary_text,
        "metadata": { "handoff": Value::Object(handoff_meta) },
        "missionState": summarized.mission_state,
    });
    if let Some(usage) = &summarized.usage {
        if let Some(cost) = usage.cost.map(escape_types::serde_helpers::finite_f64)
            && cost > 0.0
        {
            data["cost"] = json!(cost);
        }
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let cache_write = usage.cache_write_input_tokens.unwrap_or(0);
        let input = usage.non_cached_input_tokens.unwrap_or_else(|| {
            usage
                .input_tokens
                .unwrap_or(0)
                .saturating_sub(cache_read)
                .saturating_sub(cache_write)
        });
        data["tokens"] = json!({
            "input": input,
            "output": usage.output_tokens.unwrap_or(0),
            "reasoning": usage.reasoning_tokens.unwrap_or(0),
            "cache": { "read": cache_read, "write": cache_write }
        });
    }
    data
}

fn parse_level(raw: Option<&str>) -> Result<HandoffLevel, ErrorResponse> {
    match raw {
        None => Ok(HandoffLevel::Mid),
        Some(value) => HandoffLevel::parse(value).ok_or_else(|| {
            ApiError::new(
                400,
                "BadRequestError",
                format!("invalid handoff level `{value}`; expected `low`, `mid`, or `max`"),
            )
            .into()
        }),
    }
}

async fn create_handoff_session(
    store: &Store,
    source: &Value,
    source_id: &str,
    level: HandoffLevel,
    explicit_title: Option<&str>,
    model: &ModelRef,
    created: i64,
) -> Result<(String, String, Value), ErrorResponse> {
    let new_session_id = SessionId::new().into_inner();
    let directory = source
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let project_id = source
        .get("projectID")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let source_title = source.get("title").and_then(Value::as_str);
    let model_json = serde_json::to_value(model).map_err(|error| {
        ErrorResponse::from(ApiError::internal(format!(
            "model serialization failed: {error}"
        )))
    })?;
    let new_session = store
        .create_session(NewSession {
            id: new_session_id.clone(),
            parent_id: None,
            project_id: project_id.clone(),
            directory,
            title: Some(build_handoff_title(source_title, explicit_title, level)),
            agent: source
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_owned),
            model: Some(model_json),
            metadata: Some(build_handoff_metadata(
                source.get("metadata"),
                source_id,
                level,
                source_title,
                created,
            )),
            permissions: non_null(source.get("permissions")),
            time_created: created,
        })
        .await?;
    Ok((new_session_id, project_id, new_session))
}

/// `POST /api/session/:sid/handoff`
pub async fn handoff(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<HandoffBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let level = parse_level(body.level.as_deref())?;
    let copy_existing = body.copy_existing_boxes.unwrap_or(true);
    let store = require_store(&state)?;
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let source = require_session(store, &session_id).await?;
    let source_title = source.get("title").and_then(Value::as_str);

    let summarized = runtime
        .summarize_for_handoff(&session_id, level, body.note.as_deref(), body.model.clone())
        .await
        .map_err(map_handoff_runtime_error)?;
    let source_boxes = if copy_existing {
        list_source_portable_boxes(store, &session_id).await?
    } else {
        Vec::new()
    };
    let created = now_millis();
    let (new_session_id, project_id, new_session) = create_handoff_session(
        store,
        &source,
        &session_id,
        level,
        body.title.as_deref(),
        &summarized.model,
        created,
    )
    .await?;
    let (boxes, skipped) = persist_handoff_boxes(
        store,
        &new_session_id,
        &project_id,
        level,
        &summarized,
        &source_boxes,
    )
    .await;
    let message_id = MessageId::new().into_inner();
    let compaction_data = build_compaction_data(
        created,
        &session_id,
        source_title,
        level,
        &summarized,
        &boxes,
        &skipped,
    );
    store
        .append_message(NewMessage {
            id: message_id.clone(),
            session_id: new_session_id.clone(),
            kind: "compaction".to_owned(),
            data: compaction_data,
            time_created: created,
        })
        .await?;

    let event_data = created_event_data(&new_session, &state.info().version);
    publish_durable(
        &state,
        &new_session_id,
        escape_types::SessionCreated::TYPE,
        event_data,
        escape_types::SessionCreated::VERSION,
    )
    .await?;

    let mut handoff_payload = json!({
        "fromSessionID": session_id,
        "level": level.as_str(),
        "model": summarized.model,
        "messageID": message_id,
        "copyExistingBoxes": copy_existing,
        "boxes": boxes,
    });
    if !skipped.is_empty() {
        handoff_payload["skippedBoxes"] = json!(skipped);
    }
    Ok(Json(json!({
        "data": {
            "session": project_session(new_session),
            "handoff": handoff_payload,
        }
    })))
}

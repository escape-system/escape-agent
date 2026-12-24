//! `POST /api/experimental/session/{sid}/skill`: activates a configured skill by
//! enqueueing its body as a synthetic prompt.

use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::response::Response;
use escape_store::{Delivery, NewInbox};
use escape_types::{ApiError, MessageId};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::session::{notify, publish_enqueued};
use crate::data::{no_content, require_config, require_store, schema_error};
use crate::error::ErrorResponse;

use super::common::require_session;

/// `POST /api/experimental/session/:sid/skill`
#[derive(Debug, Deserialize)]
pub struct SkillBody {
    id: String,
    #[serde(default)]
    resume: Option<bool>,
}

/// `POST /api/experimental/session/:sid/skill`
pub async fn skill(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<SkillBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let store = require_store(&state)?;
    let session = require_session(store, &session_id).await?;
    let directory = session
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| state.directory().to_path_buf(), PathBuf::from);
    let (skill_name, skill_id, skill_content) = {
        let config = require_config(&state)?;
        let scoped = config.skills_for(&directory);
        let skill = scoped
            .iter()
            .find(|skill| skill.id == body.id)
            .ok_or_else(|| {
                ApiError::not_found(
                    "SkillNotFoundError",
                    format!("Skill not found: {}", body.id),
                )
                .with("skill", json!(body.id))
            })?;
        (skill.name.clone(), skill.id.clone(), skill.content.clone())
    };

    // The runtime owns loaded skill state; a synthetic inbox item carrying the
    // skill body is the durable hand-off it consumes like any other prompt.
    let text = format!(
        "<skill_content name=\"{skill_name}\">\n{}\n</skill_content>",
        skill_content.trim_end()
    );
    let id = MessageId::new().into_inner();
    let item = store
        .enqueue(NewInbox {
            id: id.clone(),
            session_id: session_id.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({
                "text": text,
                "description": format!("Activate skill {skill_id}"),
            }),
            delivery: Delivery::Steer,
        })
        .await?;
    let pub_res = publish_enqueued(&state, &session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after skill commit; still notifying runtime"
        );
    }
    if body.resume == Some(false) {
        pub_res?;
    } else {
        if let Some(runtime) = state.runtime() {
            runtime.cancel_session_retry(&session_id).await;
        }
        let notify_res = notify(&state, &session_id).await;
        pub_res?;
        notify_res?;
    }
    Ok(no_content())
}

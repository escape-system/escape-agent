//! Mission status, plan, unverified ledger state and manual checkpoints
//! (`docs/34-mission-runtime.md` §5.1.5).

use axum::Json;
use axum::extract::{Path, State};
use escape_runtime::mission::MissionRepoState;
use escape_store::{MissionRow, PlanNodeRow, StoredCheckpoint};
use escape_types::ApiError;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::{require_store, runtime_error, runtime_unavailable, session_not_found};
use crate::error::ErrorResponse;

fn mission_not_found(session_id: &str) -> ApiError {
    ApiError::not_found(
        "MissionNotFoundError",
        format!("Mission not found for session: {session_id}"),
    )
    .with("sessionID", json!(session_id))
}

/// `GET /api/session/:sid/mission`
pub async fn mission(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let mission = runtime
        .mission_for_session(&session_id)
        .await
        .map_err(runtime_error)?
        .ok_or_else(|| mission_not_found(&session_id))?;
    let plan = runtime
        .list_plan_nodes(&mission.id)
        .await
        .map_err(runtime_error)?;
    let unverified = runtime.mission_unverified_states(&session_id).await;
    let checkpoint = store.latest_checkpoint(&mission.id).await?;
    Ok(Json(envelope(mission, plan, unverified, checkpoint)))
}

/// `POST /api/session/:sid/mission/checkpoint` (no body)
pub async fn mission_checkpoint(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let info = runtime
        .mission_checkpoint(&session_id, "manual", None)
        .await
        .map_err(runtime_error)?
        .ok_or_else(|| mission_not_found(&session_id))?;
    Ok(Json(json!({
        "id": info.id.as_str(),
        "trigger": "manual",
        "created": info.created,
    })))
}

fn envelope(
    mission: MissionRow,
    plan: Vec<PlanNodeRow>,
    unverified: Vec<MissionRepoState>,
    checkpoint: Option<StoredCheckpoint>,
) -> Value {
    let mut mission_json = Map::new();
    mission_json.insert("id".to_owned(), json!(mission.id));
    mission_json.insert("rootSessionID".to_owned(), json!(mission.root_session_id));
    if let Some(parent) = mission.parent_mission_id {
        mission_json.insert("parentMissionID".to_owned(), json!(parent));
    }
    mission_json.insert("status".to_owned(), json!(mission.status));
    mission_json.insert("objective".to_owned(), json!(mission.objective));
    mission_json.insert("constraints".to_owned(), json!(mission.constraints));
    mission_json.insert(
        "capabilityProfile".to_owned(),
        mission.capability_profile.clone(),
    );
    mission_json.insert("budget".to_owned(), mission.budget);
    mission_json.insert("created".to_owned(), json!(mission.created));
    mission_json.insert("updated".to_owned(), json!(mission.updated));

    let nodes: Vec<Value> = plan
        .into_iter()
        .map(|node| {
            json!({
                "id": node.id,
                "title": node.title,
                "status": node.status,
                "dependsOn": node.depends_on,
            })
        })
        .collect();

    let unverified_values: Vec<Value> = unverified
        .into_iter()
        .map(|repo| {
            let mut entry = Map::new();
            entry.insert("repoRoot".to_owned(), json!(repo.repo_root));
            entry.insert("snapshotHash".to_owned(), json!(repo.snapshot_hash));
            let files = if repo.unverified_files.is_empty() {
                repo.dirty_files
            } else {
                repo.unverified_files
            };
            entry.insert("files".to_owned(), json!(files));
            if !repo.failed_verifications.is_empty() {
                entry.insert(
                    "failedVerifications".to_owned(),
                    json!(repo.failed_verifications),
                );
            }
            Value::Object(entry)
        })
        .collect();

    let mut body = Map::new();
    body.insert("mission".to_owned(), Value::Object(mission_json));
    body.insert("plan".to_owned(), json!({ "nodes": nodes }));
    body.insert("unverified".to_owned(), Value::Array(unverified_values));
    if let Some(checkpoint) = checkpoint {
        let mut cp = Map::new();
        cp.insert("id".to_owned(), json!(checkpoint.id));
        cp.insert("trigger".to_owned(), json!(checkpoint.trigger));
        if let Some(step) = checkpoint.step {
            cp.insert("step".to_owned(), json!(step));
        }
        cp.insert("created".to_owned(), json!(checkpoint.created));
        body.insert("checkpoint".to_owned(), Value::Object(cp));
    }
    Value::Object(body)
}

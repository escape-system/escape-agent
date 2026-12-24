//! Conveyor job routes (`/api/job/*`) and legacy `/api/experimental/lane*` aliases.

use std::path::PathBuf;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use escape_jobs::{
    JobError, JobKind, JobScheduleSpec, MergeRequest, NewJob, RestartRequest, SplitRequest,
    classify,
};
use escape_types::ApiError;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

/// Job conveyor and compatibility lane routes, mounted under the protected router.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/job", get(status).post(enqueue))
        .route("/api/job/cleanup", post(cleanup))
        .route("/api/job/terminal", delete(cleanup))
        .route("/api/job/restart", post(restart))
        .route("/api/job/merge", post(merge))
        .route("/api/job/{id}/split", post(split))
        .route("/api/job/{id}/order", post(order))
        .route("/api/job/{id}/hold", post(hold))
        .route("/api/job/{id}/release", post(release))
        .route("/api/job/{id}/cancel", post(cancel))
        .route("/api/experimental/lane", get(legacy_status))
        .route("/api/experimental/lane/{id}/order", post(order))
        .route("/api/experimental/lane/{id}/cancel", post(cancel))
}

#[derive(Debug, Default, Deserialize)]
pub struct StatusParams {
    #[serde(default)]
    lane: Option<String>,
    #[serde(default)]
    include_terminal: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateJobBody {
    #[serde(default)]
    kind: Option<JobKind>,
    #[serde(default)]
    lane: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default, alias = "sessionID")]
    owner_session: Option<String>,
    #[serde(default, alias = "notifySessionID")]
    notify_session_id: Option<String>,
    #[serde(default)]
    notify_on_finish: Option<bool>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    hold: bool,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    at_ms: Option<i64>,
    #[serde(default)]
    every_ms: Option<u64>,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    tz: Option<String>,
    #[serde(default)]
    max_runs: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderBody {
    priority: i32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBody {
    #[serde(alias = "jobIDs")]
    job_ids: Vec<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    separator: Option<String>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    hold: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitBody {
    commands: Vec<String>,
    #[serde(default)]
    sequential: bool,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartBody {
    #[serde(default, alias = "sessionID")]
    session_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    resume_prompt: Option<String>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    depends_on: Vec<String>,
}

/// `GET /api/job`
pub async fn status(
    State(state): State<AppState>,
    params: Result<Query<StatusParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let lanes = jobs.status(params.lane.as_deref()).await;
    let list = jobs
        .jobs(params.lane.as_deref(), params.include_terminal)
        .await;
    let terminal_count = jobs.terminal_count(params.lane.as_deref()).await;
    let lanes_val = serde_json::to_value(lanes)
        .map_err(|_| ErrorResponse::from(ApiError::internal("Internal error")))?;
    let jobs_val = serde_json::to_value(list)
        .map_err(|_| ErrorResponse::from(ApiError::internal("Internal error")))?;
    Ok(Json(json!({
        "data": lanes_val,
        "jobs": jobs_val,
        "terminalCount": terminal_count,
    })))
}

/// `GET /api/experimental/lane` (compatibility wrapper exposing `tickets`)
pub async fn legacy_status(
    State(state): State<AppState>,
    params: Result<Query<StatusParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let lanes = jobs.status(params.lane.as_deref()).await;
    let list = jobs
        .jobs(params.lane.as_deref(), params.include_terminal)
        .await;
    let terminal_count = jobs.terminal_count(params.lane.as_deref()).await;
    let lanes_val = serde_json::to_value(lanes)
        .map_err(|_| ErrorResponse::from(ApiError::internal("Internal error")))?;
    let list_val = serde_json::to_value(list)
        .map_err(|_| ErrorResponse::from(ApiError::internal("Internal error")))?;
    Ok(Json(json!({
        "data": lanes_val,
        "tickets": list_val.clone(),
        "jobs": list_val,
        "terminalCount": terminal_count,
    })))
}

/// `POST /api/job`
pub async fn enqueue(
    State(state): State<AppState>,
    body: Result<Json<CreateJobBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let cwd = body
        .cwd
        .as_deref()
        .map_or_else(|| state.directory().to_path_buf(), PathBuf::from);
    let command = body.command.unwrap_or_default();
    let kind = body.kind.unwrap_or_else(|| {
        if command.trim().is_empty() && body.prompt.is_some() {
            JobKind::Prompt
        } else {
            JobKind::Command
        }
    });
    if kind == JobKind::Command && command.trim().is_empty() {
        return Err(ErrorResponse::from(ApiError::bad_request(
            "command job requires non-empty `command`",
        )));
    }
    if kind == JobKind::Deploy {
        return Err(ErrorResponse::from(ApiError::bad_request(
            "use POST /api/job/deploy for deploy jobs",
        )));
    }
    let lane = body
        .lane
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| {
            if kind == JobKind::Prompt {
                "prompt".to_owned()
            } else {
                classify(&command, &cwd).map_or_else(|| "default".to_owned(), |r| r.lane)
            }
        });
    let schedule = if body.delay_ms.is_some()
        || body.at_ms.is_some()
        || body.every_ms.is_some()
        || body.cron.is_some()
    {
        Some(JobScheduleSpec {
            delay_ms: body.delay_ms,
            at_ms: body.at_ms,
            every_ms: body.every_ms,
            cron: body.cron,
            tz: body.tz,
            ends_at_ms: None,
            max_runs: body.max_runs,
        })
    } else {
        None
    };
    let notify_session_id = body
        .notify_session_id
        .or_else(|| body.owner_session.clone());
    let res = jobs
        .enqueue_detailed(
            lane,
            NewJob {
                kind,
                command,
                cwd,
                priority: body.priority.unwrap_or(0),
                owner_session: body.owner_session,
                notify_session_id,
                notify_on_finish: body.notify_on_finish.unwrap_or(true),
                prompt: body.prompt,
                reason: body.reason,
                label: body.label,
                tree_rev: None,
                depends_on: body.depends_on,
                hold: body.hold,
                schedule,
            },
        )
        .await
        .map_err(|e| ErrorResponse::from(job_error(e)))?;
    let job = jobs.job(&res.id).await;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "job": job, "subscribed": res.subscribed })),
    )
        .into_response())
}

/// `POST /api/job/restart`
pub async fn restart(
    State(state): State<AppState>,
    body: Result<Json<RestartBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let job = jobs
        .request_restart(RestartRequest {
            session_id: body.session_id,
            reason: body.reason,
            resume_prompt: body.resume_prompt,
            cwd: state.directory().to_path_buf(),
            delay_ms: body.delay_ms,
            depends_on: body.depends_on,
        })
        .await
        .map_err(|e| ErrorResponse::from(job_error(e)))?;
    let status_label = match job.state.label() {
        "pending_restart" => "restarting",
        other => other,
    };
    Ok(Json(json!({ "job": job, "status": status_label })))
}

/// `POST /api/job/merge`
pub async fn merge(
    State(state): State<AppState>,
    body: Result<Json<MergeBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let merged_ids = body.job_ids.clone();
    let job = jobs
        .merge_jobs(MergeRequest {
            job_ids: body.job_ids,
            command: body.command,
            separator: body.separator,
            priority: body.priority,
            owner_session: None,
            label: body.label,
            hold: body.hold,
        })
        .await
        .map_err(|e| ErrorResponse::from(job_error(e)))?;
    Ok(Json(json!({ "job": job, "mergedIDs": merged_ids })))
}

/// `POST /api/job/:id/split`
pub async fn split(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<SplitBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let children = jobs
        .split_job(SplitRequest {
            job_id: id.clone(),
            commands: body.commands,
            sequential: body.sequential,
            priority: body.priority,
            reason: body.reason,
        })
        .await
        .map_err(|e| ErrorResponse::from(job_error(e)))?;
    Ok(Json(json!({ "parentID": id, "jobs": children })))
}

/// `POST /api/job/:id/order`
pub async fn order(
    Path(id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<OrderBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    jobs.reorder(&id, body.priority)
        .await
        .map_err(|error| ErrorResponse::from(job_error(error)))?;
    Ok(no_content())
}

/// `POST /api/job/:id/hold`
pub async fn hold(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let job = jobs
        .hold(&id)
        .await
        .map_err(|error| ErrorResponse::from(job_error(error)))?;
    Ok(Json(json!({ "job": job })))
}

/// `POST /api/job/:id/release`
pub async fn release(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<Value>, ErrorResponse> {
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let job = jobs
        .release(&id)
        .await
        .map_err(|error| ErrorResponse::from(job_error(error)))?;
    Ok(Json(json!({ "job": job })))
}

/// `POST /api/job/cleanup` and `DELETE /api/job/terminal`
pub async fn cleanup(
    State(state): State<AppState>,
    params: Result<Query<StatusParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let lane = params.lane.as_deref().filter(|l| !l.trim().is_empty());
    let mem_cleared = jobs.clear_terminal(lane).await;
    let db_cleared = match state.store() {
        Some(store) => store
            .delete_terminal_jobs(lane)
            .await
            .map_err(|_| ErrorResponse::from(ApiError::internal("Failed to clean job history")))?,
        None => 0,
    };
    Ok(Json(json!({
        "cleared": mem_cleared.max(db_cleared),
        "memoryCleared": mem_cleared,
        "storeCleared": db_cleared,
    })))
}

/// `POST /api/job/:id/cancel`
pub async fn cancel(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    if let Some(runtime) = state.runtime() {
        runtime
            .cancel_job_with_retry_cleanup(&id)
            .await
            .map_err(|error| ErrorResponse::from(job_error(error)))?;
    } else {
        jobs.cancel(&id)
            .await
            .map_err(|error| ErrorResponse::from(job_error(error)))?;
    }
    Ok(no_content())
}

pub(crate) fn job_error(error: JobError) -> ApiError {
    match error {
        JobError::UnknownJob(id) => {
            ApiError::not_found("JobNotFoundError", format!("Job not found: {id}"))
                .with("jobID", json!(id))
        }
        JobError::NotQueued { id } => ApiError::conflict(format!(
            "Job is not queued/held/scheduled and cannot be reordered: {id}"
        ))
        .with("jobID", json!(id)),
        JobError::InvalidState { id, action, state } => ApiError::conflict(format!(
            "Cannot {action} job `{id}` while in state `{state}`"
        ))
        .with("jobID", json!(id)),
        JobError::MergeInvalid(reason)
        | JobError::SplitInvalid(reason)
        | JobError::InvalidSchedule(reason) => ApiError::bad_request(reason),
        JobError::RestartFailed(reason) => ApiError::service_unavailable(reason),
        JobError::Shutdown => ApiError::service_unavailable("job service is shut down"),
        JobError::EmptyLane => ApiError::bad_request("lane name must not be empty"),
        JobError::QueueFull { lane, max } => ApiError::new(
            429,
            "JobQueueFullError",
            format!("lane `{lane}` queue is full (max {max})"),
        )
        .with("lane", json!(lane)),
        JobError::Timeout { id, timeout_ms } => ApiError::new(
            504,
            "JobTimeoutError",
            format!("job `{id}` did not finish within {timeout_ms} ms"),
        )
        .with("jobID", json!(id)),
        JobError::BudgetExceeded {
            resource,
            required,
            available,
        } => ApiError::new(
            409,
            "ConflictError",
            format!(
                "Job budget exceeded for `{resource}`: requires {required}, available {available}"
            ),
        )
        .with("resource", json!(resource))
        .with("required", json!(required))
        .with("available", json!(available)),
    }
}

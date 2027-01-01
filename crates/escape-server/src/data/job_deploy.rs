//! Safe deploy routes (`/api/job/deploy`) for `JobKind::Deploy`
//! (`docs/34-mission-runtime.md` §6.2, §8.1).

use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use escape_jobs::{JobKind, budgets_configured};
use escape_runtime::job::deploy::{
    DeployPlanError, DeployRequest, ensure_deploy_executor, resolve_deploy_plan, validate_version,
};
use escape_store::DeployRunRow;
use escape_types::{ApiError, DeployPhase};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::data::{query_error, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;
use crate::{AppState, BusSink};

const DEFAULT_DEPLOY_LIST_LIMIT: usize = 20;
const MAX_DEPLOY_LIST_LIMIT: usize = 100;
// `Store::list_deploy_runs` clamps to its internal maximum (currently 200), so
// phase-filtered reads request a wider window before filtering and truncating.
const STORE_DEPLOY_SCAN_LIMIT: usize = 500;

/// Deploy route table merged into the protected router.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/job/deploy", get(list_deploys).post(deploy))
        .route("/api/job/deploy/{id}", get(get_deploy))
}

/// Query form `?sessionID=`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployQuery {
    #[serde(
        default,
        rename = "sessionID",
        alias = "sessionId",
        alias = "session_id"
    )]
    session_id: Option<String>,
}

/// Query form `?serviceID=&phase=&limit=`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployListQuery {
    #[serde(
        default,
        rename = "serviceID",
        alias = "serviceId",
        alias = "service_id"
    )]
    service_id: Option<String>,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// Wire projection of one persisted `deploy_run` row (optional fields omitted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployRunView {
    /// Deploy job id (`job_…`).
    #[serde(rename = "jobID")]
    pub job_id: String,
    /// Target service id from the workspace manifest.
    #[serde(rename = "serviceID")]
    pub service_id: String,
    /// Owning repository id from the workspace manifest.
    #[serde(rename = "repoID")]
    pub repo_id: String,
    /// Resolved artifact path.
    pub artifact_path: String,
    /// Live target path.
    pub target_path: String,
    /// Artifact SHA-256 digest (omitted until `staged`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_digest: Option<String>,
    /// Previous target path moved aside during swap, when recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_target_path: Option<String>,
    /// Backup path used for rollback, when recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_path: Option<String>,
    /// Current lifecycle phase (`snake_case`).
    pub phase: DeployPhase,
    /// Failure/rollback reason, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Creation timestamp in epoch milliseconds.
    pub created: i64,
    /// Last update timestamp in epoch milliseconds.
    pub updated: i64,
}

impl From<DeployRunRow> for DeployRunView {
    fn from(row: DeployRunRow) -> Self {
        Self {
            job_id: row.id,
            service_id: row.service_id,
            repo_id: row.repo_id,
            artifact_path: row.artifact_path,
            target_path: row.target_path,
            artifact_digest: (!row.artifact_digest.is_empty()).then_some(row.artifact_digest),
            previous_target_path: row.previous_target_path,
            rollback_path: row.rollback_path,
            phase: row.phase,
            error: row.error,
            created: row.created,
            updated: row.updated,
        }
    }
}

/// Response body for `GET /api/job/deploy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeployRunListResponse {
    /// Persisted deploy runs ordered newest first.
    pub runs: Vec<DeployRunView>,
}

/// Response body for `GET /api/job/deploy/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeployRunResponse {
    /// Persisted deploy run matching the requested job id.
    pub run: DeployRunView,
}

/// `GET /api/job/deploy`
///
/// Lists persisted deploy runs newest first with optional `serviceID`, `phase`
/// (exact `DeployPhase` `snake_case`) and `limit` (default `20`, clamped
/// `1..=100`). Returns `200 {"runs": [...]}`; invalid query parameters return
/// `400 SchemaError` and an unattached store returns `503`.
pub async fn list_deploys(
    State(state): State<AppState>,
    params: Result<Query<DeployListQuery>, QueryRejection>,
) -> Result<Json<DeployRunListResponse>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let service_id = params
        .service_id
        .as_deref()
        .map(str::trim)
        .filter(|service| !service.is_empty());
    let phase = match params.phase.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(value) => Some(value.parse::<DeployPhase>().map_err(|_| {
            ErrorResponse::from(query_error(format!(
                "invalid phase {value:?}; expected one of: pending, staging, staged, \
                 swapping, restarting, verifying, succeeded, failed, rolling_back, \
                 rolled_back, rollback_failed"
            )))
        })?),
    };
    let limit = params
        .limit
        .unwrap_or(DEFAULT_DEPLOY_LIST_LIMIT)
        .clamp(1, MAX_DEPLOY_LIST_LIMIT);
    let store = require_store(&state)?;
    let fetch_limit = if phase.is_some() {
        STORE_DEPLOY_SCAN_LIMIT
    } else {
        limit
    };
    let mut rows = store.list_deploy_runs(service_id, fetch_limit).await?;
    if let Some(target_phase) = phase {
        rows.retain(|row| row.phase == target_phase);
        rows.truncate(limit);
    }
    let runs = rows.into_iter().map(DeployRunView::from).collect();
    Ok(Json(DeployRunListResponse { runs }))
}

/// `GET /api/job/deploy/{id}`
///
/// Returns `200 {"run": ...}` for one persisted deploy run, `404`
/// `DeployRunNotFoundError` when absent, or `503` when the store is unattached.
pub async fn get_deploy(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<DeployRunResponse>, ErrorResponse> {
    let store = require_store(&state)?;
    let row = store
        .get_deploy_run(&id)
        .await?
        .ok_or_else(|| deploy_run_not_found(&id))?;
    Ok(Json(DeployRunResponse {
        run: DeployRunView::from(row),
    }))
}

/// `POST /api/job/deploy`
///
/// Creates a held deploy job, persists its `deploy_run` row in `pending`
/// synchronously, then releases the job to the conveyor and returns `201`
/// `{job, subscribed: true}`. Validation errors map to `404` (unknown
/// service/repo/session), `409` (invalid/unconfigured/DB target/budget) or
/// `503` (store/jobs unavailable).
#[allow(clippy::too_many_lines)]
pub async fn deploy(
    State(state): State<AppState>,
    params: Result<Query<DeployQuery>, QueryRejection>,
    body: Result<Json<DeployRequest>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let Json(mut request) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let jobs = state
        .jobs()
        .ok_or_else(|| ApiError::service_unavailable("job service not attached"))?;
    let store = require_store(&state)?;
    let requested_session = params
        .session_id
        .or_else(|| request.session_id.clone())
        .map(|session| session.trim().to_owned())
        .filter(|session| !session.is_empty());
    let session_dir = if let Some(session_id) = requested_session.as_deref() {
        let session = store
            .get_session(session_id)
            .await
            .map_err(|error| {
                ErrorResponse::from(ApiError::internal(format!(
                    "session lookup failed: {error}"
                )))
            })?
            .ok_or_else(|| ErrorResponse::from(session_not_found(session_id)))?;
        session
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from)
    } else {
        None
    };
    request.session_id = requested_session;
    if let Some(version) = request.version.as_deref() {
        validate_version(version)
            .map_err(|error| ErrorResponse::from(ApiError::conflict(error.to_string())))?;
    }
    let manifest = load_manifest_for(&state, session_dir.as_deref())?;
    let plan = resolve_deploy_plan(&manifest, &request).map_err(plan_error)?;
    ensure_deploy_executor(
        jobs,
        Arc::clone(store),
        Arc::new(BusSink::from_state(&state)),
    );
    let budgets = if budgets_configured(&manifest.budgets) {
        manifest.budgets.clone()
    } else {
        jobs.budgets()
    };
    jobs.preflight_budgets_with(&budgets, "deploy", JobKind::Deploy)
        .await
        .map_err(|error| ErrorResponse::from(super::job::job_error(error)))?;
    let new_job = plan.new_job(true);
    let metadata = plan.metadata();
    let enqueued = jobs
        .enqueue_with_metadata("deploy".to_owned(), new_job, metadata)
        .await
        .map_err(|error| ErrorResponse::from(super::job::job_error(error)))?;
    let row = plan.run_row(&enqueued.id, escape_types::now_millis());
    if let Err(error) = store.save_deploy_run(row).await {
        let _ = jobs.cancel(&enqueued.id).await;
        return Err(ErrorResponse::from(ApiError::internal(format!(
            "failed to create deploy run: {error}"
        ))));
    }
    let released = match jobs.release(&enqueued.id).await {
        Ok(job) => job,
        Err(error) => {
            let _ = jobs.cancel(&enqueued.id).await;
            return Err(ErrorResponse::from(super::job::job_error(error)));
        }
    };
    let job = jobs.job(&released.id).await.unwrap_or(released);
    Ok((
        StatusCode::CREATED,
        Json(json!({ "job": job, "subscribed": true })),
    )
        .into_response())
}

fn load_manifest_for(
    state: &AppState,
    session_dir: Option<&std::path::Path>,
) -> Result<escape_config::WorkspaceManifest, ErrorResponse> {
    if let Some(dir) = session_dir {
        let manifest = escape_config::load_workspace_manifest(dir).map_err(|error| {
            tracing::warn!(
                directory = %dir.display(),
                %error,
                "session workspace manifest is invalid for deploy"
            );
            ErrorResponse::from(ApiError::new(
                500,
                "WorkspaceManifestError",
                format!("invalid workspace manifest: {error}"),
            ))
        })?;
        if manifest.present() {
            return Ok(manifest);
        }
    }
    escape_config::load_workspace_manifest(state.directory()).map_err(|error| {
        tracing::warn!(
            directory = %state.directory().display(),
            %error,
            "workspace manifest is invalid for deploy"
        );
        ErrorResponse::from(ApiError::new(
            500,
            "WorkspaceManifestError",
            format!("invalid workspace manifest: {error}"),
        ))
    })
}

fn plan_error(error: DeployPlanError) -> ErrorResponse {
    match error {
        DeployPlanError::ServiceNotFound(service) => ErrorResponse::from(
            ApiError::not_found(
                "ServiceNotFoundError",
                format!("Service not found: {service}"),
            )
            .with("serviceID", json!(service)),
        ),
        DeployPlanError::RepoNotFound(repo) => ErrorResponse::from(
            ApiError::not_found("RepoNotFoundError", format!("Repository not found: {repo}"))
                .with("repoID", json!(repo)),
        ),
        DeployPlanError::Invalid(message) => ErrorResponse::from(ApiError::conflict(message)),
    }
}

fn deploy_run_not_found(id: &str) -> ApiError {
    ApiError::not_found(
        "DeployRunNotFoundError",
        format!("Deploy run not found: {id}"),
    )
    .with("jobID", json!(id))
}

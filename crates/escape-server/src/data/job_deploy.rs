//! Safe deploy route (`POST /api/job/deploy`) for `JobKind::Deploy`
//! (`docs/34-mission-runtime.md` §6.2, §8.1).

use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use escape_jobs::{JobKind, budgets_configured};
use escape_runtime::job::deploy::{
    DeployPlanError, DeployRequest, ensure_deploy_executor, resolve_deploy_plan, validate_version,
};
use escape_types::ApiError;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::data::{query_error, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;
use crate::{AppState, BusSink};

/// Deploy route table merged into the protected router.
pub fn routes() -> Router<AppState> {
    Router::new().route("/api/job/deploy", post(deploy))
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

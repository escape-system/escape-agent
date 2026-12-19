//! Remote sync, log, conflicts, stash, and blame handlers for `/api/vcs/*`.

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use escape_types::LocationEnvelope;
use serde::Deserialize;
use serde_json::Value;

use super::{emit_status_updated, require_repo};
use crate::AppState;
use crate::data::location;
use crate::data::session::LocationQuery;
use crate::data::vcs::ops;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FetchBody {
    remote: Option<String>,
    prune: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PullBody {
    remote: Option<String>,
    branch: Option<String>,
    rebase: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PushBody {
    remote: Option<String>,
    branch: Option<String>,
    set_upstream: bool,
    force_with_lease: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LogParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    path: Option<String>,
    search: Option<String>,
    limit: Option<usize>,
    skip: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ConflictResolveBody {
    path: String,
    strategy: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StashSaveBody {
    message: Option<String>,
    include_untracked: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BlameParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    path: String,
    rev: Option<String>,
}

/// `GET /api/vcs/remote`
pub async fn remotes(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::list_remotes(&root).await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/fetch`
pub async fn fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<FetchBody>, JsonRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::git_fetch(&root, body.remote.as_deref(), body.prune).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/pull`
pub async fn pull(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<PullBody>, JsonRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::git_pull(
        &root,
        body.remote.as_deref(),
        body.branch.as_deref(),
        body.rebase,
    )
    .await?;
    emit_status_updated(&state, &resolved, &root, true).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/push`
pub async fn push(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<PushBody>, JsonRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::git_push(
        &root,
        body.remote.as_deref(),
        body.branch.as_deref(),
        body.set_upstream,
        body.force_with_lease,
    )
    .await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/log`
pub async fn log(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LogParams>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::git_log(
        &root,
        params.reference.as_deref(),
        params.path.as_deref(),
        params.search.as_deref(),
        params.limit.unwrap_or(50),
        params.skip.unwrap_or(0),
    )
    .await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/conflicts`
pub async fn conflicts(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::list_conflicts(&root).await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/conflict/resolve`
pub async fn conflict_resolve(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<ConflictResolveBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::resolve_conflict(&root, &body.path, &body.strategy).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(no_content())
}

/// `POST /api/vcs/abort`
pub async fn abort(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::abort_operation(&root).await?;
    emit_status_updated(&state, &resolved, &root, true).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/stash`
pub async fn stash_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::list_stashes(&root).await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/stash`
pub async fn stash_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<StashSaveBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::save_stash(&root, body.message.as_deref(), body.include_untracked).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(no_content())
}

/// `POST /api/vcs/stash/{index}/apply`
pub async fn stash_apply(
    State(state): State<AppState>,
    AxumPath(index): AxumPath<usize>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::stash_action(&root, index, "apply").await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/stash/{index}/pop`
pub async fn stash_pop(
    State(state): State<AppState>,
    AxumPath(index): AxumPath<usize>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::stash_action(&root, index, "pop").await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `DELETE /api/vcs/stash/{index}`
pub async fn stash_drop(
    State(state): State<AppState>,
    AxumPath(index): AxumPath<usize>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::stash_action(&root, index, "drop").await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/stash/{index}/diff`
pub async fn stash_diff(
    State(state): State<AppState>,
    AxumPath(index): AxumPath<usize>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::stash_action(&root, index, "diff").await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/blame`
pub async fn blame(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<BlameParams>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::git_blame(&root, &params.path, params.rev.as_deref()).await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

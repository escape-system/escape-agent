//! Staging, hunk, commit, and branch write handlers for `/api/vcs/*`.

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
pub struct PathsBody {
    paths: Vec<String>,
    all: bool,
    untracked: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HunkBody {
    action: String,
    patch: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CommitBody {
    message: String,
    amend: bool,
    signoff: bool,
    all: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BranchCreateBody {
    name: String,
    start_point: Option<String>,
    checkout: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BranchCheckoutBody {
    name: String,
    create: bool,
    force: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BranchDeleteParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    name: String,
    force: Option<bool>,
}

/// `POST /api/vcs/stage`
pub async fn stage(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<PathsBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::stage_paths(&root, &body.paths, body.all).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(no_content())
}

/// `POST /api/vcs/unstage`
pub async fn unstage(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<PathsBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::unstage_paths(&root, &body.paths, body.all).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(no_content())
}

/// `POST /api/vcs/discard`
pub async fn discard(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<PathsBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::discard_paths(&root, &body.paths, body.untracked, body.all).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(no_content())
}

/// `POST /api/vcs/hunk`
pub async fn hunk(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<HunkBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::apply_hunk(&root, &body.action, &body.patch).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(no_content())
}

/// `POST /api/vcs/commit`
pub async fn commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<CommitBody>, JsonRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::create_commit(&root, &body.message, body.amend, body.signoff, body.all).await?;
    emit_status_updated(&state, &resolved, &root, false).await;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/commit/last`
pub async fn commit_last(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::last_commit(&root).await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/commit/{oid}`
pub async fn commit_detail(
    State(state): State<AppState>,
    AxumPath(oid): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    let data = ops::commit_detail(&root, &oid).await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/branch`
pub async fn branch_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<BranchCreateBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::create_branch(
        &root,
        &body.name,
        body.start_point.as_deref(),
        body.checkout,
    )
    .await?;
    emit_status_updated(&state, &resolved, &root, true).await;
    Ok(no_content())
}

/// `POST /api/vcs/branch/checkout`
pub async fn branch_checkout(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    body: Result<Json<BranchCheckoutBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let Json(body) = body.map_err(|e| ErrorResponse::from(schema_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::checkout_branch(&root, &body.name, body.create, body.force).await?;
    emit_status_updated(&state, &resolved, &root, true).await;
    Ok(no_content())
}

/// `DELETE /api/vcs/branch`
pub async fn branch_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<BranchDeleteParams>, QueryRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|e| ErrorResponse::from(query_error(e)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = require_repo(&resolved.path()).await?;
    ops::delete_branch(&root, &params.name, params.force.unwrap_or(false)).await?;
    emit_status_updated(&state, &resolved, &root, true).await;
    Ok(no_content())
}

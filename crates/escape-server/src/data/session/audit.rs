//! Session Audit self-diagnostics route (`docs/34-mission-runtime.md` §6.3,
//! §8.1): `GET /api/session/{sid}/audit`.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use escape_runtime::audit::AuditScope;
use escape_types::audit::SessionAuditReport;
use serde::Deserialize;

use crate::AppState;
use crate::data::{
    query_error, require_store, runtime_error, runtime_unavailable, session_not_found,
};
use crate::error::ErrorResponse;

/// Query form `?scope=tree|session&since=<epoch_ms>`.
#[derive(Debug, Default, Deserialize)]
pub struct AuditParams {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    since: Option<i64>,
}

/// `GET /api/session/:sid/audit`
///
/// Returns the bare on-demand `SessionAuditReport` JSON (camelCase, optional
/// fields omitted). Invalid query parameters are `400 SchemaError`, an unknown
/// session is `404 SessionNotFoundError`, and a missing store/runtime is `503`.
pub async fn audit(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    params: Result<Query<AuditParams>, QueryRejection>,
) -> Result<Json<SessionAuditReport>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let scope = match params.scope.as_deref().map(str::trim) {
        None | Some("") => AuditScope::Tree,
        Some(value) => AuditScope::parse(value).ok_or_else(|| {
            ErrorResponse::from(query_error(format!(
                "invalid scope {value:?}; expected `tree` or `session`"
            )))
        })?,
    };
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let report = runtime
        .session_audit_report(&session_id, scope, params.since)
        .await
        .map_err(runtime_error)?;
    Ok(Json(report))
}

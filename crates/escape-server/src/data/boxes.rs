//! Experimental context box routes: list/search, write, and delete across
//! `project` (default cross-session project store), `tree`, and `session`
//! scopes.

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use escape_store::{BOX_SCOPES, BoxQuery, BoxSearchQuery, WriteBox};
use escape_types::ApiError;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::location;
use crate::data::{no_content, query_error, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;

/// `GET /api/experimental/boxes`
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    /// `project` (default), `tree`, or `session`.
    scope: Option<String>,
    /// Explicit project id for `project` scope (falls back to session's project or location).
    #[serde(rename = "projectID")]
    project_id: Option<String>,
    /// Session id used to resolve `tree`/`session` root or project fallback.
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    /// Case-insensitive substring query; when non-empty the route searches.
    query: Option<String>,
    kind: Option<String>,
    prefix: Option<String>,
    tag: Option<String>,
    include_expired: Option<bool>,
    cursor: Option<String>,
    limit: Option<usize>,
}

/// `POST /api/experimental/boxes`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteBody {
    key: String,
    content: String,
    scope: Option<String>,
    #[serde(rename = "projectID")]
    project_id: Option<String>,
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    title: Option<String>,
    description: Option<String>,
    kind: Option<String>,
    tags: Option<Vec<String>>,
    append: Option<bool>,
    expected_revision: Option<i64>,
}

/// `GET /api/experimental/boxes`
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let store = require_store(&state)?;
    let scope = normalize_scope(params.scope.as_deref())?;
    let (project_id, root_id, session_id) = resolve_scope_targets(
        &state,
        &headers,
        &scope,
        params.project_id,
        params.session_id,
    )
    .await?;

    if let Some(query) = params.query.filter(|query| !query.trim().is_empty()) {
        let hits = store
            .search_boxes(BoxSearchQuery {
                project_id,
                root_id,
                scope: Some(scope),
                session_id,
                kind: params.kind,
                prefix: params.prefix,
                tag: params.tag,
                include_expired: params.include_expired.unwrap_or(false),
                query,
                limit: params.limit.unwrap_or(0),
            })
            .await?;
        return Ok(Json(json!({ "data": hits })));
    }

    let page = store
        .list_boxes(BoxQuery {
            project_id,
            root_id,
            scope: Some(scope),
            session_id,
            kind: params.kind,
            prefix: params.prefix,
            tag: params.tag,
            cursor: params.cursor,
            include_expired: params.include_expired.unwrap_or(false),
            limit: params.limit.unwrap_or(0),
        })
        .await?;
    let mut response = json!({
        "data": page.items,
        "hasMore": page.has_more,
    });
    if let Some(next_cursor) = page.next_cursor {
        response["nextCursor"] = Value::String(next_cursor);
    }
    Ok(Json(response))
}

/// `POST /api/experimental/boxes`
pub async fn write(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<WriteBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let store = require_store(&state)?;
    if body.content.trim().is_empty() {
        return Err(ApiError::bad_request("box `content` must not be empty").into());
    }
    let scope = normalize_scope(body.scope.as_deref())?;
    let (project_id, root_id, session_id) =
        resolve_scope_targets(&state, &headers, &scope, body.project_id, body.session_id).await?;
    let item = store
        .write_box_scoped(
            WriteBox {
                project_id,
                root_id,
                owner_session: session_id.unwrap_or_default(),
                scope: Some(scope),
                key: body.key,
                title: body.title,
                description: body.description,
                kind: body.kind,
                tags: body.tags,
                content: body.content,
                expected_revision: body.expected_revision.filter(|r| *r > 0),
            },
            body.append.unwrap_or(false),
        )
        .await?;
    Ok(Json(json!({ "data": item })))
}

/// `DELETE /api/experimental/boxes/:id`
pub async fn remove(
    Path(id): Path<String>,
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let store = require_store(&state)?;
    if store.delete_box_by_id(&id).await? {
        Ok(no_content())
    } else {
        Err(ApiError::not_found("NotFoundError", format!("Box not found: {id}")).into())
    }
}

fn normalize_scope(scope: Option<&str>) -> Result<String, ErrorResponse> {
    let scope = scope
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("project");
    if !BOX_SCOPES.contains(&scope) {
        return Err(ApiError::bad_request(format!(
            "unknown box scope {scope:?}; expected tree, session, or project"
        ))
        .into());
    }
    Ok(scope.to_owned())
}

async fn resolve_scope_targets(
    state: &AppState,
    headers: &HeaderMap,
    scope: &str,
    explicit_project: Option<String>,
    explicit_session: Option<String>,
) -> Result<(Option<String>, String, Option<String>), ErrorResponse> {
    let store = require_store(state)?;
    let session_id = explicit_session
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if scope == "project" {
        let project_id = match explicit_project
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
        {
            Some(pid) => pid,
            None => project_from_session_or_location(state, headers, session_id.as_deref()).await?,
        };
        return Ok((Some(project_id), String::new(), session_id));
    }

    let Some(sid) = session_id else {
        return Err(
            ApiError::bad_request(format!("box scope {scope:?} requires a sessionID")).into(),
        );
    };
    let node = store
        .session_node(&sid)
        .await?
        .ok_or_else(|| ErrorResponse::from(session_not_found(&sid)))?;
    Ok((None, node.root_id, Some(sid)))
}

async fn project_from_session_or_location(
    state: &AppState,
    headers: &HeaderMap,
    session_id: Option<&str>,
) -> Result<String, ErrorResponse> {
    if let Some(session_id) = session_id {
        let store = require_store(state)?;
        let session = store
            .get_session(session_id)
            .await?
            .ok_or_else(|| ErrorResponse::from(session_not_found(session_id)))?;
        let project = session
            .get("projectID")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        return Ok(project);
    }
    Ok(location::resolve(state, headers, None, None)
        .project
        .id
        .as_str()
        .to_owned())
}

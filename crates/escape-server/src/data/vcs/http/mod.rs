//! HTTP handlers for the location-scoped VCS routes.

mod sync;
mod write;

use std::collections::HashMap;
use std::path::Path;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use escape_types::{ApiError, EventEnvelope, LocationEnvelope};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::location;
use crate::data::session::LocationQuery;
use crate::data::{no_content, query_error};
use crate::error::ErrorResponse;

use super::cache::{
    cached_current_branch, cached_default_branch, cached_repository_root, dir_mtime,
    snapshot_for_root,
};
use super::diff::{diff_rows, single_file_patch, untracked_stats_batch};
use super::git::{git_failure, git_text, has_head, is_directory, repository_root, run_git};
use super::ops;
use super::refs::base_value;
use super::status::{numstat, status_changes};
use super::{DEFAULT_CONTEXT, FULL_CONTEXT};

pub use sync::{
    abort, blame, conflict_resolve, conflicts, fetch, log, pull, push, remotes, stash_apply,
    stash_diff, stash_drop, stash_list, stash_pop, stash_save,
};
pub use write::{
    branch_checkout, branch_create, branch_delete, commit, commit_detail, commit_last, discard,
    hunk, stage, unstage,
};

#[derive(Debug, Deserialize)]
pub struct BranchParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    search: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct DiffParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    mode: String,
    base: Option<String>,
    context: Option<u32>,
    untracked: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DiffFileParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    path: String,
    mode: Option<String>,
    base: Option<String>,
    context: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct InitParams {
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
    provider: Option<String>,
}

pub(super) fn publish_vcs_event(
    state: &AppState,
    resolved: &location::RequestLocation,
    event_type: &'static str,
    data: Value,
) {
    let envelope = EventEnvelope::from_parts(
        escape_types::EventId::new(),
        Some(escape_types::now_millis()),
        event_type,
        None,
        Some(resolved.event()),
        data,
        None,
    );
    state.publish(envelope);
}

pub(super) async fn require_repo(directory: &Path) -> Result<std::path::PathBuf, ErrorResponse> {
    repository_root(directory).await?.ok_or_else(|| {
        ErrorResponse::from(ApiError::new(
            400,
            "InvalidRequestError",
            "Directory is not a git repository",
        ))
    })
}

pub(super) async fn emit_status_updated(
    state: &AppState,
    resolved: &location::RequestLocation,
    root: &Path,
    include_branch: bool,
) {
    state.vcs_cache().invalidate_root(root);
    if include_branch {
        let branch = cached_current_branch(state, root).await.ok().flatten();
        let mut payload = Map::new();
        if let Some(name) = branch {
            payload.insert("name".into(), json!(name));
        }
        publish_vcs_event(
            state,
            resolved,
            "vcs.branch.updated",
            Value::Object(payload),
        );
    }
    publish_vcs_event(state, resolved, "vcs.status.updated", json!({}));
}

/// `GET /api/vcs`
pub async fn info(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.directory.as_deref()).await;
    let directory = resolved.path();

    let mut data = Map::new();
    let mut branch = Map::new();
    if let Some(root) = cached_repository_root(&state, &directory).await? {
        data.insert("provider".to_owned(), json!("git"));
        if let Some(current) = cached_current_branch(&state, &root).await? {
            branch.insert("current".to_owned(), json!(current));
        }
        if let Some(default) = cached_default_branch(&state, &root).await? {
            branch.insert("default".to_owned(), json!(default.name));
        }
    }
    data.insert("branch".to_owned(), Value::Object(branch));
    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        Value::Object(data),
    )))
}

/// `GET /api/vcs/base`
pub async fn base(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.directory.as_deref()).await;
    let directory = resolved.path();

    let mut data = Value::Null;
    if cached_repository_root(&state, &directory).await?.is_some() && has_head(&directory).await? {
        data = base_value(&directory).await?;
    }
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/status`
pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.directory.as_deref()).await;
    let directory = resolved.path();

    let mut entries = Vec::new();
    if let Some(root) = cached_repository_root(&state, &directory).await? {
        let stamp = snapshot_for_root(&root).await;
        let dir_for_mtime = directory.clone();
        let mtime = tokio::task::spawn_blocking(move || dir_mtime(&dir_for_mtime))
            .await
            .ok()
            .flatten();
        if let Some(ref current_stamp) = stamp
            && let Some(cached) =
                state
                    .vcs_cache()
                    .get_status(&directory, &root, current_stamp, mtime)
        {
            return Ok(Json(LocationEnvelope::new(resolved.reference(), cached)));
        }

        let mut changes = status_changes(&directory, "all").await?;
        changes.sort_by(|a, b| a.file.cmp(&b.file));
        let file_stats = if has_head(&directory).await? {
            numstat(&directory, "HEAD", None).await?
        } else {
            HashMap::new()
        };
        let untracked_files: Vec<String> = changes
            .iter()
            .filter(|change| !file_stats.contains_key(&change.file) && change.status == "added")
            .map(|change| change.file.clone())
            .collect();
        let untracked_counts = untracked_stats_batch(&root, &untracked_files).await;
        for change in changes {
            let (additions, deletions) = match file_stats.get(&change.file) {
                Some(stat) => *stat,
                None if change.status == "added" => untracked_counts
                    .get(&change.file)
                    .copied()
                    .unwrap_or((0, 0)),
                None => (0, 0),
            };
            entries.push(json!({
                "file": change.file,
                "additions": additions,
                "deletions": deletions,
                "status": change.status,
            }));
        }
        let payload = Value::Array(entries);
        if let Some(current_stamp) = stamp {
            state
                .vcs_cache()
                .put_status(&directory, &root, current_stamp, mtime, payload.clone());
        }
        return Ok(Json(LocationEnvelope::new(resolved.reference(), payload)));
    }
    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        Value::Array(entries),
    )))
}

/// `GET /api/vcs/summary` — rich grouped git status + branch/upstream/state.
pub async fn summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved =
        location::resolve_async(&state, &headers, None, params.directory.as_deref()).await;
    let directory = resolved.path();
    let Some(root) = cached_repository_root(&state, &directory).await? else {
        return Ok(Json(LocationEnvelope::new(
            resolved.reference(),
            json!({
                "detached": false,
                "ahead": 0,
                "behind": 0,
                "conflicted": [],
                "staged": [],
                "unstaged": [],
                "untracked": [],
            }),
        )));
    };
    let stamp = snapshot_for_root(&root).await;
    let root_for_mtime = root.clone();
    let mtime = tokio::task::spawn_blocking(move || dir_mtime(&root_for_mtime))
        .await
        .ok()
        .flatten();
    if let Some(ref current_stamp) = stamp
        && let Some(cached) = state.vcs_cache().get_summary(&root, current_stamp, mtime)
    {
        return Ok(Json(LocationEnvelope::new(resolved.reference(), cached)));
    }
    let data = ops::workspace_summary(&root).await?;
    if let Some(current_stamp) = stamp {
        state
            .vcs_cache()
            .put_summary(&root, current_stamp, mtime, data.clone());
    }
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `GET /api/vcs/branch`
pub async fn branches(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<BranchParams>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    if params.limit == Some(0) {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            "limit must be positive",
        )));
    }
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let directory = resolved.path();

    let mut branches: Vec<String> = Vec::new();
    if cached_repository_root(&state, &directory).await?.is_some() {
        let text = git_text(
            &directory,
            &[
                "for-each-ref",
                "--sort=refname",
                "--sort=-committerdate",
                "--format=%(refname:lstrip=2)%00%(symref)",
                "refs/heads",
                "refs/remotes",
            ],
            256 * 1024,
        )
        .await?
        .unwrap_or_default();
        let search = params
            .search
            .as_deref()
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty());
        let limit = params.limit.unwrap_or(50).min(100);
        branches = text
            .lines()
            .filter_map(|line| {
                let (name, symref) = line.split_once('\0').unwrap_or((line, ""));
                if !symref.trim().is_empty() {
                    return None;
                }
                let trimmed = name.trim();
                if trimmed.is_empty() || trimmed.ends_with("/HEAD") {
                    return None;
                }
                Some(trimmed)
            })
            .filter(|line| {
                search
                    .as_deref()
                    .is_none_or(|needle| line.to_lowercase().contains(needle))
            })
            .take(limit)
            .map(str::to_owned)
            .collect();
    }
    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        Value::Array(branches.into_iter().map(Value::String).collect()),
    )))
}

/// `GET /api/vcs/diff`
pub async fn diff(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<DiffParams>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let context = params.context.unwrap_or(DEFAULT_CONTEXT);
    let untracked = match params.untracked.as_deref() {
        None | Some("files") => "all",
        Some("folders") => "normal",
        Some(other) => {
            return Err(ErrorResponse::from(ApiError::new(
                400,
                "SchemaError",
                format!("Invalid untracked value {other:?}; expected files or folders"),
            )));
        }
    };
    let mode = match params.mode.as_str() {
        "working" | "branch" | "committed" => params.mode.clone(),
        other => {
            return Err(ErrorResponse::from(ApiError::new(
                400,
                "SchemaError",
                format!("Invalid mode {other:?}; expected working, branch or committed"),
            )));
        }
    };
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let directory = resolved.path();

    let mut rows = Vec::new();
    if let Some(root) = cached_repository_root(&state, &directory).await? {
        rows = diff_rows(
            &directory,
            &root,
            &mode,
            params.base.as_deref(),
            context,
            untracked,
        )
        .await?;
    }
    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        Value::Array(rows),
    )))
}

/// `GET /api/vcs/diff/file` — single-file patch (defaults to full context).
pub async fn diff_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<DiffFileParams>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let directory = resolved.path();
    let root = require_repo(&directory).await?;
    let mode = params.mode.as_deref().unwrap_or("working");
    let context = params.context.unwrap_or(FULL_CONTEXT);
    let data = single_file_patch(
        &directory,
        &root,
        &params.path,
        mode,
        params.base.as_deref(),
        context,
    )
    .await?;
    Ok(Json(LocationEnvelope::new(resolved.reference(), data)))
}

/// `POST /api/vcs/init`
pub async fn init(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<InitParams>, QueryRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let directory = resolved.path();
    if !is_directory(&directory).await {
        return Err(ErrorResponse::from(
            ApiError::new(
                400,
                "InvalidRequestError",
                "Project directory does not exist",
            )
            .with("field", json!("location")),
        ));
    }
    if repository_root(&directory).await?.is_some() {
        return Err(ErrorResponse::from(ApiError::conflict(
            "Project already has version control",
        )));
    }
    match params.provider.as_deref() {
        None | Some("git") => {}
        Some(provider) => {
            return Err(ErrorResponse::from(
                ApiError::new(
                    400,
                    "InvalidRequestError",
                    format!("Unknown VCS provider: {provider}"),
                )
                .with("field", json!("provider")),
            ));
        }
    }
    let output = run_git(&directory, &["init"], 4096).await?;
    if !output.ok() {
        return Err(ErrorResponse::from(git_failure("git init", &output)));
    }
    state.vcs_cache().invalidate_dir(&directory);
    publish_vcs_event(&state, &resolved, "worktree.updated", json!({}));
    emit_status_updated(&state, &resolved, &directory, true).await;
    Ok(no_content())
}

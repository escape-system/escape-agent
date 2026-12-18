//! `GET /api/fs/find?query=&type=&limit=` recursive search.

use std::path::Path;

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use escape_types::{ApiError, LocationEnvelope};
use ignore::WalkBuilder;
use serde::Deserialize;

use crate::AppState;
use crate::data::location;
use crate::data::query_error;
use crate::error::ErrorResponse;

use super::entries::{entry_for, is_listable};
use super::errors::internal;
use super::paths::canonical_root;
use super::types::FsEntry;

const DEFAULT_FIND_LIMIT: usize = 100;
const MAX_FIND_LIMIT: usize = 1000;

/// `GET /api/fs/find?query=&type=&limit=`
pub async fn find(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<FindQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Vec<FsEntry>>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = canonical_root(&resolved)?;
    let kind = parse_find_type(params.kind.as_deref())?;
    let limit = match params.limit.as_deref() {
        None | Some("") => DEFAULT_FIND_LIMIT,
        Some(raw) => raw.trim().parse::<usize>().map_err(|_| {
            ErrorResponse::from(ApiError::new(
                400,
                "SchemaError",
                format!("Invalid find limit: {raw}"),
            ))
        })?,
    }
    .min(MAX_FIND_LIMIT);

    let query = params.query;
    let include_gitignored = params
        .no_ignore
        .unwrap_or_else(escape_tools::search_defaults::include_gitignored);
    let include_hidden = params
        .hidden
        .unwrap_or_else(escape_tools::search_defaults::include_hidden);
    let entries = tokio::task::spawn_blocking(move || {
        walk(
            &root,
            &query,
            kind,
            limit,
            include_gitignored,
            include_hidden,
        )
    })
    .await
    .map_err(|error| ErrorResponse::from(internal(error)))?;

    Ok(Json(LocationEnvelope::new(resolved.reference(), entries)))
}

/// `GET /api/fs/find` query.
#[derive(Debug, Deserialize)]
pub struct FindQuery {
    query: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    limit: Option<String>,
    no_ignore: Option<bool>,
    hidden: Option<bool>,
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindType {
    All,
    File,
    Directory,
}

fn parse_find_type(value: Option<&str>) -> Result<FindType, ErrorResponse> {
    match value.unwrap_or("all") {
        "all" | "" => Ok(FindType::All),
        "file" => Ok(FindType::File),
        "directory" => Ok(FindType::Directory),
        other => Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            format!("Unknown find type {other:?}; expected all, file or directory"),
        ))),
    }
}

fn walk(
    root: &Path,
    query: &str,
    kind: FindType,
    limit: usize,
    include_gitignored: bool,
    include_hidden: bool,
) -> Vec<FsEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let needle = query.to_lowercase();
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(!include_gitignored)
        .require_git(false)
        .hidden(!include_hidden)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"));
    let mut entries = Vec::new();
    for entry in builder.build().flatten() {
        if entries.len() >= limit {
            break;
        }
        if entry.depth() == 0 {
            continue;
        }
        let file_type = entry.file_type();
        let selected = match kind {
            FindType::File => file_type.is_some_and(|value| value.is_file()),
            FindType::Directory => file_type.is_some_and(|value| value.is_dir()),
            FindType::All => true,
        };
        if !selected {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap_or(path);
        if !relative.to_string_lossy().to_lowercase().contains(&needle) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !is_listable(&meta) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(entry) = entry_for(root, name, path, &meta) {
            entries.push(entry);
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
}

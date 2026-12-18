//! `GET /api/fs/list?path=` directory listing.

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use escape_types::LocationEnvelope;
use serde::Deserialize;

use crate::AppState;
use crate::data::location;
use crate::data::query_error;
use crate::error::ErrorResponse;

use super::entries::{entry_for, is_listable};
use super::errors::{file_not_found, internal};
use super::paths::{canonical_root, navigate};
use super::types::{FsEntry, FsEntryKind};

/// `GET /api/fs/list?path=`
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Vec<FsEntry>>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let reference = resolved.reference();
    let entries = tokio::task::spawn_blocking(move || -> Result<Vec<FsEntry>, ErrorResponse> {
        let root = canonical_root(&resolved)?;
        let target = match params.path.as_deref() {
            None | Some("") => root.clone(),
            Some(path) => navigate(&root, path)?,
        };

        let directory = std::fs::read_dir(&target)
            .map_err(|_| ErrorResponse::from(file_not_found(&target.to_string_lossy())))?;
        let mut entries = Vec::new();
        for item in directory {
            let entry = item.map_err(|error| ErrorResponse::from(internal(error)))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !is_listable(&meta) {
                continue;
            }
            if let Some(entry) = entry_for(&root, name, &path, &meta) {
                entries.push(entry);
            }
        }
        entries.sort_by_cached_key(|entry| {
            (
                kind_rank(entry.kind),
                entry.name.to_lowercase(),
                entry.name.clone(),
            )
        });
        Ok(entries)
    })
    .await
    .map_err(|error| ErrorResponse::from(internal(error)))??;

    Ok(Json(LocationEnvelope::new(reference, entries)))
}

/// `GET /api/fs/list` query.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    path: Option<String>,
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
}

fn kind_rank(kind: FsEntryKind) -> u8 {
    match kind {
        FsEntryKind::Directory => 0,
        FsEntryKind::File => 1,
    }
}

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::Query;
use axum::extract::State;
use axum::extract::rejection::QueryRejection;
use axum::http::HeaderMap;
use oc_types::{ApiError, LocationEnvelope};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::AppState;
use crate::data::fs;
use crate::data::location;
use crate::data::query_error;
use crate::error::ErrorResponse;

/// Largest raw body `fs/write` accepts.
pub(super) const MAX_WRITE_BYTES: usize = 64 * 1024 * 1024;
/// Header fallback for `fs/write`'s `path` query parameter.
const PATH_HEADER: &str = "x-opencode-path";

/// `POST /api/experimental/fs/write`
///
/// The raw body is written atomically (temporary file plus rename) after
/// resolving `path` inside the request location. Missing parent directories
/// are created; `..` and symlink escapes are rejected.
pub(super) async fn write_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<WriteQuery>, QueryRejection>,
    body: Body,
) -> Result<Json<LocationEnvelope<Value>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let raw_path = query_path(&headers, &params)?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = fs::canonical_root(&resolved)?;
    let target = fs::confined_target(&root, &raw_path)?;
    if tokio::fs::metadata(&target)
        .await
        .is_ok_and(|meta| meta.is_dir())
    {
        return Err(ErrorResponse::from(ApiError::new(
            400,
            "IsDirectoryError",
            format!("Path is a directory: {raw_path}"),
        )));
    }
    let parent = target.parent().ok_or_else(|| {
        ErrorResponse::from(ApiError::new(
            400,
            "BadRequestError",
            "A file path is required",
        ))
    })?;
    let file_name = target.file_name().ok_or_else(|| {
        ErrorResponse::from(ApiError::new(
            400,
            "BadRequestError",
            "A file path is required",
        ))
    })?;

    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|error| ErrorResponse::from(fs::internal(error)))?;
    // Directory creation happens after the first check; repeat it on the
    // canonical parent so a concurrently swapped symlink cannot escape.
    let canonical_parent = tokio::fs::canonicalize(parent)
        .await
        .map_err(|error| ErrorResponse::from(fs::internal(error)))?;
    if !canonical_parent.starts_with(&root) {
        return Err(ErrorResponse::from(fs::file_not_found(&raw_path)));
    }
    let target = canonical_parent.join(file_name);

    let bytes = to_bytes(body, MAX_WRITE_BYTES).await.map_err(|_| {
        ErrorResponse::from(ApiError::new(
            413,
            "RequestTooLargeError",
            format!("Request body exceeds the {MAX_WRITE_BYTES}-byte write limit"),
        ))
    })?;
    write_atomically(&target, &bytes)
        .await
        .map_err(|error| ErrorResponse::from(fs::internal(error)))?;

    Ok(Json(LocationEnvelope::new(
        resolved.reference(),
        json!({"path": fs::display_path(&target)}),
    )))
}

/// `fs/write` query: `path` plus the shared deep-object location.
#[derive(Debug, Deserialize)]
pub(super) struct WriteQuery {
    path: Option<String>,
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
}

/// Resolve the write path from the query, then the `x-opencode-path` header.
fn query_path(headers: &HeaderMap, params: &WriteQuery) -> Result<String, ErrorResponse> {
    params
        .path
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            headers
                .get(PATH_HEADER)
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .ok_or_else(|| {
            ErrorResponse::from(ApiError::new(
                400,
                "BadRequestError",
                "A file path is required: pass ?path= or the x-opencode-path header",
            ))
        })
}

/// Write `data` to a temporary sibling and rename it over `target`.
async fn write_atomically(target: &Path, data: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "target has no parent")
    })?;
    let name = target.file_name().map_or_else(
        || "file".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{name}.{}.{sequence}.tmp", std::process::id()));

    let result = async {
        let mut file = tokio::fs::File::create(&temp).await?;
        file.write_all(data).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&temp, target).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

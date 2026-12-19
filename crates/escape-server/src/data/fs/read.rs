//! `GET /api/fs/read/*` raw file reads with `ETag` and single-range support.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    LAST_MODIFIED,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use escape_types::ApiError;
use sha2::{Digest, Sha256};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Threshold above which `fs/read` streams straight from disk without buffering
/// the entire file into memory or running SHA-256 on the async worker.
const STREAM_THRESHOLD_BYTES: u64 = 1024 * 1024;

use crate::AppState;
use crate::data::location;
use crate::data::query_error;
use crate::data::session::LocationQuery;
use crate::error::ErrorResponse;

use super::errors::{file_not_found, internal};
use super::paths::{canonical_root, confined};

/// Largest file `fs/read` will open. Larger files get `413`.
const MAX_READ_BYTES: u64 = 64 * 1024 * 1024;

/// `GET /api/fs/read/*`
pub async fn read(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let resolved_for_fs = resolved.clone();
    let path_for_fs = path.clone();
    let target = tokio::task::spawn_blocking(move || {
        let root = canonical_root(&resolved_for_fs)?;
        confined(&root, &path_for_fs)
    })
    .await
    .map_err(|error| ErrorResponse::from(internal(error)))??;

    let meta = fs::metadata(&target)
        .await
        .map_err(|_| ErrorResponse::from(file_not_found(&path)))?;
    if meta.file_type().is_dir() {
        return Err(ErrorResponse::from(is_directory(&path)));
    }
    if !meta.file_type().is_file() {
        // Devices, FIFOs and sockets can block forever or never end; they are
        // not addressable through this route.
        return Err(ErrorResponse::from(file_not_found(&path)));
    }
    if meta.len() > MAX_READ_BYTES {
        return Err(ErrorResponse::from(read_too_large(&path)));
    }

    let len = meta.len();
    let modified_sys = meta.modified().unwrap_or(UNIX_EPOCH);
    let modified = http_date(modified_sys);
    let content_type = mime_guess::from_path(&target)
        .first_or_octet_stream()
        .essence_str()
        .to_owned();
    let requested = headers
        .get("range")
        .and_then(|value| value.to_str().ok())
        .map_or(ByteRange::Full, |value| parse_range(value, len));

    // Large files or range requests stream straight from disk (zero full-file
    // RAM buffering and zero sync SHA-256 on Tokio worker threads).
    if len > STREAM_THRESHOLD_BYTES || !matches!(requested, ByteRange::Full) {
        return serve_streamed_read(
            &target,
            &path,
            &headers,
            len,
            modified_sys,
            modified,
            content_type,
            requested,
        )
        .await;
    }

    // Small files (<= 1 MiB): strong content ETag computed off the async worker.
    let file = fs::File::open(&target)
        .await
        .map_err(|_| ErrorResponse::from(file_not_found(&path)))?;
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(STREAM_THRESHOLD_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ErrorResponse::from(file_not_found(&path)))?;
    if bytes.len() as u64 > MAX_READ_BYTES {
        return Err(ErrorResponse::from(read_too_large(&path)));
    }
    let (bytes, etag) = tokio::task::spawn_blocking(move || {
        let tag = etag(&bytes);
        (bytes, tag)
    })
    .await
    .map_err(|error| ErrorResponse::from(internal(error)))?;

    if etag_matches(&headers, &etag) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(ETAG, etag)
            .header(LAST_MODIFIED, modified)
            .body(Body::empty())
            .map_err(|error| ErrorResponse::from(internal(error)));
    }

    let len = bytes.len() as u64;
    let body = Bytes::from(bytes);
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, len)
        .header(ETAG, etag)
        .header(LAST_MODIFIED, modified)
        .header(ACCEPT_RANGES, "bytes")
        .header(CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .map_err(|error| ErrorResponse::from(internal(error)))
}

#[allow(clippy::too_many_arguments)]
async fn serve_streamed_read(
    target: &std::path::Path,
    path: &str,
    headers: &HeaderMap,
    len: u64,
    modified_sys: std::time::SystemTime,
    modified: String,
    content_type: String,
    requested: ByteRange,
) -> Result<Response, ErrorResponse> {
    let nanos = modified_sys
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let weak_etag = format!("W/\"{len:x}-{nanos:x}\"");
    if etag_matches(headers, &weak_etag) {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(ETAG, weak_etag)
            .header(LAST_MODIFIED, modified)
            .body(Body::empty())
            .map_err(|error| ErrorResponse::from(internal(error)));
    }
    let mut file = fs::File::open(target)
        .await
        .map_err(|_| ErrorResponse::from(file_not_found(path)))?;
    let (status, content_range, stream_len) = match requested {
        ByteRange::Full => (StatusCode::OK, None, len),
        ByteRange::Partial { start, end } => {
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|error| ErrorResponse::from(internal(error)))?;
            (
                StatusCode::PARTIAL_CONTENT,
                Some(format!("bytes {start}-{end}/{len}")),
                end - start + 1,
            )
        }
        ByteRange::Unsatisfiable => {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(CONTENT_RANGE, format!("bytes */{len}"))
                .header(ACCEPT_RANGES, "bytes")
                .body(Body::empty())
                .map_err(|error| ErrorResponse::from(internal(error)));
        }
    };
    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, content_type)
        .header(CONTENT_LENGTH, stream_len)
        .header(ETAG, weak_etag)
        .header(LAST_MODIFIED, modified)
        .header(ACCEPT_RANGES, "bytes")
        .header(CACHE_CONTROL, "no-cache");
    if let Some(range) = content_range {
        builder = builder.header(CONTENT_RANGE, range);
    }
    builder
        .body(Body::from_stream(file_stream(file, stream_len)))
        .map_err(|error| ErrorResponse::from(internal(error)))
}

fn file_stream(
    file: fs::File,
    remaining: u64,
) -> impl futures_util::stream::Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    futures_util::stream::unfold((file, remaining), |(mut file, left)| async move {
        if left == 0 {
            return None;
        }
        let to_read = usize::try_from(left.min(64 * 1024)).unwrap_or(64 * 1024);
        let mut buf = vec![0_u8; to_read];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(Bytes::from(buf)), (file, left.saturating_sub(n as u64))))
            }
            Err(err) => Some((Err(err), (file, 0))),
        }
    })
}

fn is_directory(path: &str) -> ApiError {
    ApiError::new(
        400,
        "IsDirectoryError",
        format!("Path is a directory: {path}"),
    )
    .with("path", serde_json::json!(path))
}

fn read_too_large(path: &str) -> ApiError {
    ApiError::new(
        413,
        "RequestTooLargeError",
        format!("File exceeds the {MAX_READ_BYTES}-byte read limit: {path}"),
    )
}

fn etag(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    format!("\"{}\"", escape_types::hex::encode(digest))
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate).trim() == etag
            })
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

/// Parse a single byte range. Multi-range and malformed headers mean "send the
/// whole file", exactly as the upstream route documents.
fn parse_range(value: &str, len: u64) -> ByteRange {
    let Some(spec) = value.trim().strip_prefix("bytes=") else {
        return ByteRange::Full;
    };
    let mut ranges = spec.split(',');
    let Some(first) = ranges.next() else {
        return ByteRange::Full;
    };
    if ranges.next().is_some() {
        return ByteRange::Full;
    }
    let Some((start, end)) = first.trim().split_once('-') else {
        return ByteRange::Full;
    };
    let start = start.trim();
    let end = end.trim();

    if start.is_empty() {
        let Ok(suffix) = end.parse::<u64>() else {
            return ByteRange::Full;
        };
        if suffix == 0 || len == 0 {
            return ByteRange::Unsatisfiable;
        }
        return ByteRange::Partial {
            start: len.saturating_sub(suffix),
            end: len - 1,
        };
    }

    let Ok(start) = start.parse::<u64>() else {
        return ByteRange::Full;
    };
    if start >= len {
        return ByteRange::Unsatisfiable;
    }
    let end = if end.is_empty() {
        len - 1
    } else {
        let Ok(end) = end.parse::<u64>() else {
            return ByteRange::Full;
        };
        end.min(len - 1)
    };
    if start > end {
        return ByteRange::Unsatisfiable;
    }
    ByteRange::Partial { start, end }
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// RFC 7231 IMF-fixdate, e.g. `Thu, 01 Jan 1970 00:00:00 GMT`.
fn http_date(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |value| value.as_secs());
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let remainder = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let weekday = usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    let month_name = usize::try_from(month.saturating_sub(1)).unwrap_or(0);
    format!(
        "{}, {day:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        WEEKDAYS[weekday],
        MONTHS[month_name],
        remainder / 3600,
        (remainder % 3600) / 60,
        remainder % 60,
    )
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 {
        z / 146_097
    } else {
        (z - 146_096) / 146_097
    };
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

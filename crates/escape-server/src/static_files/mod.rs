//! High-speed static web app serving: `web/dist` with SPA fallback, `RwLock`
//! LRU in-memory cache, zero-copy pre-compressed `.br` / `.gz` serving,
//! immutable asset stat-skipping, streaming large files via `ReaderStream`,
//! strong `ETag` / `304`, and exact cache rules.

mod cache;
mod encoding;

use std::path::Path;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, ETAG, VARY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use percent_encoding::percent_decode_str;

use crate::AppState;

use cache::{
    CachedStatic, GZIP_THRESHOLD_BYTES, MAX_CACHED_FILE_BYTES, ResolveOutcome, cache_control_for,
    resolve_static_target,
};
use encoding::{
    compress_gzip, compute_etag, encoding_quality, etag_matches, is_compressible, pick_sidecar,
    sidecar_path, stamp_etag, stamp_of,
};

pub(crate) use cache::StaticCache;

/// Try to serve a static asset without request headers.
pub async fn serve(state: &AppState, method: &Method, path: &str) -> Option<Response> {
    serve_with_headers(state, method, path, &HeaderMap::new()).await
}

/// Try to serve a static asset with `If-None-Match` and `Accept-Encoding` support.
/// Returns `None` for non-GET/HEAD requests so the caller can emit the method error.
pub(crate) async fn serve_with_headers(
    state: &AppState,
    method: &Method,
    path: &str,
    req_headers: &HeaderMap,
) -> Option<Response> {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return None;
    }
    let dist = state.web_dist()?;

    let decoded = percent_decode_str(path).decode_utf8().ok()?;
    if decoded.contains('\0') {
        return Some(not_found());
    }

    let relative = decoded.trim_start_matches('/');
    // Sourcemaps are never served.
    if Path::new(relative)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("map"))
    {
        return Some(not_found());
    }

    let is_asset = relative.starts_with("_assets/")
        || relative.starts_with("icons/")
        || relative.starts_with("assets/");
    let cache = state.static_cache();

    // Fast path: content-hashed immutable `_assets/*` hit directly with zero
    // filesystem syscalls (`tokio::fs::metadata` skipped completely).
    if is_asset && let Some(entry) = cache.get_immutable(relative) {
        return Some(build_cached_response(method, req_headers, &entry));
    }

    let (file, meta) = match resolve_static_target(cache, dist, relative, is_asset).await {
        ResolveOutcome::Found(file, meta) => (file, meta),
        ResolveOutcome::NotFound => return Some(not_found()),
        ResolveOutcome::NotReady => return Some(not_ready()),
    };

    let stamp = stamp_of(&meta);
    if let Some(entry) = cache.get_fresh(&file, stamp) {
        cache.try_touch(&file, entry.immutable);
        return Some(build_cached_response(method, req_headers, &entry));
    }

    let cache_control = cache_control_for(relative, &file, is_asset);
    let immutable = cache_control.contains("immutable");
    let mime = mime_guess::from_path(&file).first_or_octet_stream();
    let compressible = is_compressible(mime.as_ref());
    let content_type = HeaderValue::from_str(mime.as_ref())
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));

    let check_sidecars = match file.parent() {
        Some(parent) if compressible => cache.dir_has_sidecars(parent).await,
        _ => false,
    };

    // Large files (>2 MiB): stream via `file_stream` with zero full-file RAM
    // buffering and zero sync SHA-256 on Tokio worker threads.
    if meta.len() > MAX_CACHED_FILE_BYTES as u64 {
        return Some(
            serve_large_static(
                method,
                req_headers,
                &file,
                meta.len(),
                stamp,
                cache_control,
                content_type,
                compressible,
                check_sidecars,
            )
            .await,
        );
    }

    let Ok(bytes) = tokio::fs::read(&file).await else {
        cache.evict(&file, relative);
        return Some(if is_asset { not_found() } else { not_ready() });
    };

    let brotli_sidecar = if check_sidecars && bytes.len() > GZIP_THRESHOLD_BYTES {
        tokio::fs::read(&sidecar_path(&file, "br"))
            .await
            .ok()
            .map(Bytes::from)
    } else {
        None
    };

    let (etag_header, raw, gzip) = tokio::task::spawn_blocking(move || {
        let etag = compute_etag(&bytes);
        let raw = Bytes::from(bytes);
        let gzip = if raw.len() > GZIP_THRESHOLD_BYTES && compressible {
            compress_gzip(&raw)
        } else {
            None
        };
        (etag, raw, gzip)
    })
    .await
    .unwrap_or_else(|_| (stamp_etag(stamp.0, stamp.1), Bytes::new(), None));

    let entry = Arc::new(CachedStatic {
        len: stamp.0,
        modified_nanos: stamp.1,
        immutable,
        compressible,
        etag: etag_header,
        content_type,
        cache_control,
        raw,
        gzip,
        brotli: brotli_sidecar,
    });
    cache.insert(file, Arc::clone(&entry));
    Some(build_cached_response(method, req_headers, &entry))
}

#[allow(clippy::too_many_arguments)]
async fn serve_large_static(
    method: &Method,
    req_headers: &HeaderMap,
    file: &Path,
    file_len: u64,
    stamp: (u64, Option<u128>),
    cache_control: &'static str,
    content_type: HeaderValue,
    compressible: bool,
    check_sidecars: bool,
) -> Response {
    let etag_header = stamp_etag(stamp.0, stamp.1);
    if etag_matches(req_headers, &etag_header) {
        return not_modified(&etag_header, cache_control, compressible);
    }

    let (selected_path, encoding, wire_len) =
        pick_sidecar(file, file_len, req_headers, compressible, check_sidecars).await;
    let mut response = if *method == Method::HEAD {
        StatusCode::OK.into_response()
    } else {
        let Ok(handle) = tokio::fs::File::open(&selected_path).await else {
            return not_found();
        };
        Body::from_stream(encoding::file_stream(handle, wire_len)).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, content_type);
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(wire_len));
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if compressible {
        headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
    }
    if let Some(enc) = encoding {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static(enc));
    }
    headers.insert(ETAG, etag_header);
    response
}

fn build_cached_response(
    method: &Method,
    req_headers: &HeaderMap,
    entry: &CachedStatic,
) -> Response {
    if etag_matches(req_headers, &entry.etag) {
        return not_modified(&entry.etag, entry.cache_control, entry.compressible);
    }

    let br_q = encoding_quality(req_headers, "br").unwrap_or(0.0);
    let gz_q = encoding_quality(req_headers, "gzip").unwrap_or(0.0);
    let chosen: (&Bytes, Option<&'static str>) = if let Some(br) = entry.brotli.as_ref()
        && br_q > 0.0
        && br_q >= gz_q
    {
        (br, Some("br"))
    } else if let Some(gz) = entry.gzip.as_ref()
        && gz_q > 0.0
    {
        (gz, Some("gzip"))
    } else {
        (&entry.raw, None)
    };

    // Zero-copy `Body::from(bytes.clone())` preserves `Content-Length` and
    // avoids chunked transfer framing overhead.
    let mut response = if *method == Method::HEAD {
        StatusCode::OK.into_response()
    } else {
        Body::from(chosen.0.clone()).into_response()
    };

    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, entry.content_type.clone());
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(entry.cache_control));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(chosen.0.len()));
    if entry.compressible {
        headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
    }
    headers.insert(ETAG, entry.etag.clone());
    if let Some(encoding) = chosen.1 {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    response
}

fn not_modified(etag: &HeaderValue, cache_control: &'static str, compressible: bool) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if compressible {
        headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
    }
    headers.insert(ETAG, etag.clone());
    response
}

fn not_found() -> Response {
    let mut response = (StatusCode::NOT_FOUND, "").into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn not_ready() -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        "Web UI is not built. Run ui/build.sh (or set ESCAPE_WEB_DIST) and restart.\n",
    )
        .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

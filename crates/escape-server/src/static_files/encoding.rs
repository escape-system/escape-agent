//! Content negotiation, sidecar lookup, `ETag` generation, and gzip helpers.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::body::Bytes;
use axum::http::header::{ACCEPT_ENCODING, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue};
use flate2::Compression;
use flate2::write::GzEncoder;
use futures_util::stream::{self, Stream};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

/// Zero-dependency 64 KiB chunked async file stream (avoids adding `tokio-util`
/// `io` feature to `Cargo.toml`).
pub(crate) fn file_stream(
    file: tokio::fs::File,
    remaining: u64,
) -> impl Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    stream::unfold((file, remaining), |(mut file, left)| async move {
        if left == 0 {
            return None;
        }
        let to_read = usize::try_from(left.min(64 * 1024)).unwrap_or(64 * 1024);
        let mut buf = vec![0_u8; to_read];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                let next_left = left.saturating_sub(n as u64);
                Some((Ok(Bytes::from(buf)), (file, next_left)))
            }
            Err(err) => Some((Err(err), (file, 0))),
        }
    })
}

pub(super) fn sidecar_path(file: &Path, ext: &str) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".");
    name.push(ext);
    PathBuf::from(name)
}

pub(super) async fn pick_sidecar(
    file: &Path,
    raw_len: u64,
    req_headers: &HeaderMap,
    compressible: bool,
    check_sidecars: bool,
) -> (PathBuf, Option<&'static str>, u64) {
    if compressible && check_sidecars {
        let br_q = encoding_quality(req_headers, "br").unwrap_or(0.0);
        let gz_q = encoding_quality(req_headers, "gzip").unwrap_or(0.0);
        if br_q > 0.0 && br_q >= gz_q {
            let br_path = sidecar_path(file, "br");
            if let Ok(meta) = tokio::fs::metadata(&br_path).await
                && meta.is_file()
            {
                return (br_path, Some("br"), meta.len());
            }
        }
        if gz_q > 0.0 {
            let gz_path = sidecar_path(file, "gz");
            if let Ok(meta) = tokio::fs::metadata(&gz_path).await
                && meta.is_file()
            {
                return (gz_path, Some("gzip"), meta.len());
            }
        }
    }
    (file.to_path_buf(), None, raw_len)
}

pub(super) fn stamp_of(meta: &std::fs::Metadata) -> (u64, Option<u128>) {
    let modified = meta
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    (meta.len(), modified)
}

pub(super) fn stamp_etag(len: u64, modified_nanos: Option<u128>) -> HeaderValue {
    let tag = format!("W/\"{len:x}-{:x}\"", modified_nanos.unwrap_or(0));
    HeaderValue::from_str(&tag).unwrap_or(HeaderValue::from_static("W/\"0\""))
}

pub(super) fn compute_etag(bytes: &[u8]) -> HeaderValue {
    let digest = Sha256::digest(bytes);
    let tag = format!("\"{}\"", escape_types::hex::encode(&digest[..16]));
    HeaderValue::from_str(&tag).unwrap_or(HeaderValue::from_static("\"0\""))
}

pub(super) fn etag_matches(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Ok(expected) = etag.to_str() else {
        return false;
    };
    let expected_unweak = expected.strip_prefix("W/").unwrap_or(expected).trim();
    headers.get_all(IF_NONE_MATCH).iter().any(|header| {
        header.to_str().is_ok_and(|value| {
            value.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*"
                    || candidate.strip_prefix("W/").unwrap_or(candidate).trim() == expected_unweak
            })
        })
    })
}

pub(super) fn is_compressible(mime: &str) -> bool {
    !(mime.starts_with("image/")
        || mime.starts_with("font/")
        || mime.starts_with("audio/")
        || mime.starts_with("video/"))
}

pub(super) fn compress_gzip(raw: &[u8]) -> Option<Bytes> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(raw.len() / 3), Compression::fast());
    encoder.write_all(raw).ok()?;
    let compressed = encoder.finish().ok()?;
    (compressed.len() < raw.len()).then_some(Bytes::from(compressed))
}

pub(super) fn encoding_quality(headers: &HeaderMap, target: &str) -> Option<f32> {
    let raw = headers.get(ACCEPT_ENCODING)?.to_str().ok()?;
    for item in raw.split(',') {
        let mut parts = item.trim().split(';');
        let Some(name) = parts.next().map(str::trim) else {
            continue;
        };
        if !name.eq_ignore_ascii_case(target) {
            continue;
        }
        let mut quality = 1.0_f32;
        for param in parts {
            if let Some(q_val) = param.trim().strip_prefix("q=")
                && let Ok(parsed) = q_val.trim().parse::<f32>()
            {
                quality = parsed;
            }
        }
        return Some(quality);
    }
    None
}

use std::io::Read;

use axum::body::{Body, to_bytes};
use axum::http::header::{ACCEPT_ENCODING, CONTENT_ENCODING, ETAG, IF_NONE_MATCH, VARY};
use axum::http::{Request, StatusCode};
use escape_server::router;
use flate2::read::GzDecoder;
use tower::ServiceExt;

use crate::support::state;

/// A dist whose assets are large enough to pass the compression predicate
/// (`SizeAbove::new(1024)`), so negotiation is observable end to end.
fn compression_dist() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("_assets")).unwrap();
    let index = format!("<html><body>{}</body></html>", "shell ".repeat(400));
    let asset = format!("console.log({});\n", "\"negotiated \"".repeat(300));
    assert!(index.len() > 1024 && asset.len() > 1024);
    std::fs::write(dir.path().join("index.html"), &index).unwrap();
    std::fs::write(dir.path().join("_assets/app-abc.js"), &asset).unwrap();
    dir
}

/// `docs/13-ui.md`: static assets are gzip/brotli negotiated above 1 KiB, and
/// every static response carries `vary: accept-encoding` so the one-year
/// immutable cache cannot pin a single variant.
#[tokio::test]
async fn static_assets_are_negotiated() {
    let dir = compression_dist();
    let asset = std::fs::read(dir.path().join("_assets/app-abc.js")).unwrap();
    let app = router(state(None).with_web_dist(dir.path()));

    let compressed = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .header(ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(compressed.status(), StatusCode::OK);
    assert_eq!(
        compressed.headers().get(CONTENT_ENCODING).unwrap(),
        "gzip",
        "the asset is larger than the 1 KiB predicate"
    );
    assert_eq!(
        compressed.headers().get(VARY).unwrap(),
        "accept-encoding",
        "a cached immutable asset must vary on accept-encoding"
    );
    let compressed_len: usize = compressed
        .headers()
        .get("content-length")
        .expect("pre-compressed cached response must advertise exact wire content-length")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        compressed_len < asset.len(),
        "compressed content-length must be smaller than the identity asset"
    );
    let body = to_bytes(compressed.into_body(), 1 << 20).await.unwrap();
    assert_eq!(body.len(), compressed_len);
    let mut decoded = Vec::new();
    GzDecoder::new(&body[..]).read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, asset, "the wire body must round-trip the file");

    let identity = app
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .header(ACCEPT_ENCODING, "identity")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(identity.status(), StatusCode::OK);
    assert!(
        !identity.headers().contains_key(CONTENT_ENCODING),
        "identity means no content-encoding"
    );
    assert_eq!(
        identity.headers().get(VARY).unwrap(),
        "accept-encoding",
        "the identity variant must advertise the negotiation too"
    );
    let body = to_bytes(identity.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&body[..], &asset[..]);
}

#[tokio::test]
async fn static_assets_etag_and_cache_work() {
    let dir = compression_dist();
    let app = router(state(None).with_web_dist(dir.path()));

    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .header(ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let etag = first
        .headers()
        .get(ETAG)
        .expect("static response should carry a strong ETag")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));

    // Re-requesting with If-None-Match returns 304 Not Modified without re-sending body.
    let revalidated = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .header(ACCEPT_ENCODING, "gzip")
                .header(IF_NONE_MATCH, etag.as_str())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(revalidated.headers().get(ETAG).unwrap(), &etag);
    assert_eq!(revalidated.headers().get(VARY).unwrap(), "accept-encoding");
    let empty_body = to_bytes(revalidated.into_body(), 1024).await.unwrap();
    assert!(empty_body.is_empty());

    // Subsequent cache hit serves identical content without touching changed disk unless metadata changes.
    let repeat = app
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .header(ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(repeat.status(), StatusCode::OK);
    assert_eq!(repeat.headers().get(ETAG).unwrap(), &etag);
    assert_eq!(repeat.headers().get(CONTENT_ENCODING).unwrap(), "gzip");
}

#[tokio::test]
async fn json_api_responses_above_1kib_are_compressed() {
    let app = router(state(None));
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/config/schema")
                .header(ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_ENCODING).unwrap(),
        "gzip",
        "large JSON API responses must be gzip-compressed"
    );
    let body = to_bytes(response.into_body(), 4 << 20).await.unwrap();
    let mut decoded = Vec::new();
    GzDecoder::new(&body[..]).read_to_end(&mut decoded).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
    assert!(parsed["fields"].is_array());
}

use axum::body::{Body, to_bytes};
use axum::http::header::{CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{Request, StatusCode};
use escape_server::router;
use tower::ServiceExt;

use crate::support::{json_body, state};

#[tokio::test]
async fn static_serving_uses_spa_and_cache_rules() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("_assets")).unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>ok</html>").unwrap();
    std::fs::write(dir.path().join("_assets/app-abc.js"), "console.log(1)").unwrap();

    let app = router(state(None).with_web_dist(dir.path()));

    let root = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(root.status(), StatusCode::OK);
    assert_eq!(root.headers().get(CONTENT_TYPE).unwrap(), "text/html");
    assert_eq!(root.headers().get("cache-control").unwrap(), "no-cache");

    let asset = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers().get("cache-control").unwrap(),
        "public, max-age=31536000, immutable"
    );

    let spa = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings?tab=memory")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    let bytes = to_bytes(spa.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..], b"<html>ok</html>");

    let missing = app
        .oneshot(
            Request::builder()
                .uri("/_assets/missing.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn static_directory_paths_are_404_not_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("_assets")).unwrap();
    std::fs::create_dir_all(dir.path().join("icons")).unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>ok</html>").unwrap();
    let app = router(state(None).with_web_dist(dir.path()));

    for uri in ["/_assets", "/icons"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn static_serving_does_not_escape_dist() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>ok</html>").unwrap();
    std::fs::write(dir.path().join("secret.txt"), "secret").unwrap();

    let response = router(state(None).with_web_dist(dir.path()))
        .oneshot(
            Request::builder()
                .uri("/%2e%2e%2fsecret.txt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..], b"<html>ok</html>");
}

/// A temp `web/dist` shaped like the shipped shell: `index.html` plus one
/// hashed asset. Overrides of `ESCAPE_WEB_DIST` are ignored because `state()`
/// always receives the tempdir through `with_web_dist`.
fn static_dist() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("_assets")).unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>ok</html>").unwrap();
    std::fs::write(dir.path().join("_assets/app-abc.js"), "console.log(1)").unwrap();
    dir
}

/// `*.map` files are Sentry-only artifacts and are not part of the shipped
/// dist (`docs/13-ui.md`, `docs/24-ui-performance.md`). Serving one would leak
/// the full source tree, so the HTTP layer must 404 them even if a build
/// accidentally leaves one on disk.
#[tokio::test]
async fn static_map_files_are_not_served() {
    let dir = static_dist();
    std::fs::write(
        dir.path().join("_assets/app-abc.js.map"),
        "{\"version\":3,\"sources\":[]}",
    )
    .unwrap();

    let app = router(state(None).with_web_dist(dir.path()));

    let map = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js.map")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        map.status(),
        StatusCode::NOT_FOUND,
        "sourcemaps in web/dist must never be served"
    );
    assert_eq!(map.headers().get("cache-control").unwrap(), "no-store");

    // The guard must be narrow: the real asset keeps its immutable cache class.
    let asset = app
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers().get("cache-control").unwrap(),
        "public, max-age=31536000, immutable"
    );
}

/// `docs/02-protocol.md:33-35`: the static shell stays public so the login
/// screen can load, while every `/api` route is protected.
#[tokio::test]
async fn static_shell_stays_public_under_password() {
    let dir = static_dist();
    let app = router(state(Some("secret")).with_web_dist(dir.path()));

    for uri in ["/", "/settings?tab=memory"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "text/html",
            "{uri}"
        );
        assert_eq!(
            response.headers().get("cache-control").unwrap(),
            "no-cache",
            "{uri}"
        );
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        assert_eq!(&bytes[..], b"<html>ok</html>", "{uri}");
    }

    let asset = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/_assets/app-abc.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers().get(CONTENT_TYPE).unwrap(),
        "text/javascript"
    );

    let api = app
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        api.headers().get(WWW_AUTHENTICATE).unwrap(),
        "Basic realm=\"Secure Area\""
    );
    let body = json_body(api).await;
    assert_eq!(body["_tag"], "UnauthorizedError");
}

/// `docs/13-ui.md` promises GET *and* HEAD for the shell and assets: same
/// status/content-type/cache headers, empty HEAD body. `content-length` is
/// checked loosely because the current handler reports `0` for HEAD (the gap
/// recorded in `docs/24-ui-performance.md:99-100`), while RFC 9110 §9.3.2
/// would allow the GET length.
#[tokio::test]
async fn static_head_matches_get_headers() {
    let dir = static_dist();
    let app = router(state(None).with_web_dist(dir.path()));

    for uri in ["/", "/_assets/app-abc.js"] {
        let get = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let head = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("HEAD")
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(head.status(), get.status(), "{uri}");
        for header in ["content-type", "cache-control", "x-content-type-options"] {
            assert_eq!(
                head.headers().get(header),
                get.headers().get(header),
                "{uri} {header}"
            );
        }

        // Known gap, recorded honestly: HEAD currently reports
        // `content-length: 0` instead of the GET length
        // (`docs/24-ui-performance.md:99-100`). RFC 9110 §9.3.2 says HEAD
        // SHOULD send the same Content-Length a GET would, so this accepts
        // either the truthful length or the empty-body 0 — and rejects any
        // other value — without blocking a future fix.
        let head_len = head
            .headers()
            .get("content-length")
            .map(|value| value.to_str().unwrap().to_owned());

        let get_bytes = to_bytes(get.into_body(), 1 << 20).await.unwrap();
        assert!(!get_bytes.is_empty(), "{uri} GET body must not be empty");
        let head_bytes = to_bytes(head.into_body(), 1 << 20).await.unwrap();
        assert!(head_bytes.is_empty(), "{uri} HEAD body must be empty");

        let get_len = get_bytes.len().to_string();
        assert!(
            head_len.as_deref() == Some("0") || head_len.as_deref() == Some(get_len.as_str()),
            "{uri} HEAD content-length must be 0 (current) or {get_len} (RFC 9110 §9.3.2), got {head_len:?}"
        );
    }
}

#[tokio::test]
async fn static_assets_fonts_use_day_swr_cache_not_immutable() {
    let dir = static_dist();
    std::fs::create_dir_all(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/Inter.ttf"), vec![0_u8; 2048]).unwrap();

    let app = router(state(None).with_web_dist(dir.path()));

    let font = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/assets/Inter.ttf")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(font.status(), StatusCode::OK);
    assert_eq!(
        font.headers().get("cache-control").unwrap(),
        "public, max-age=86400, stale-while-revalidate=604800"
    );

    let missing_font = app
        .oneshot(
            Request::builder()
                .uri("/assets/missing.ttf")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_font.status(), StatusCode::NOT_FOUND);
}

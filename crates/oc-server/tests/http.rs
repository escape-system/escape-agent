//! Scenario tests through the real router.

use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::header::{
    ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, COOKIE, ETAG, HOST,
    IF_NONE_MATCH, LOCATION, ORIGIN, SET_COOKIE, VARY, WWW_AUTHENTICATE,
};
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::read::GzDecoder;
use http_body_util::BodyExt;
use oc_server::{AppState, router};
use oc_types::{EventEnvelope, ServerInfo, ServerPaths};
use serde_json::{Value, json};
use std::io::Read;
use tower::ServiceExt;

fn state(password: Option<&str>) -> AppState {
    AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        password.map(str::to_owned),
        std::env::temp_dir(),
    )
    .without_web_dist()
}

async fn json_body(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn info_has_the_upstream_shape() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["version"], "0.0.0-test");
    assert_eq!(body["pid"], 4242);
    assert!(body["paths"]["tmp"].is_string());
    assert!(body.get("capabilities").is_none());
}

#[tokio::test]
async fn auth_required_and_accepted() {
    let app = router(state(Some("secret")));

    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauthorized.headers().get(WWW_AUTHENTICATE).unwrap(),
        "Basic realm=\"Secure Area\""
    );
    let body = json_body(unauthorized).await;
    assert_eq!(body["_tag"], "UnauthorizedError");

    let token = BASE64.encode("opencode:secret");
    let authorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .header(AUTHORIZATION, format!("Basic {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authorized.status(), StatusCode::OK);

    let query_token = token
        .replace('+', "%2B")
        .replace('/', "%2F")
        .replace('=', "%3D");
    let via_query = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/info?auth_token={query_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(via_query.status(), StatusCode::OK);
}

#[tokio::test]
async fn host_header_must_name_a_served_host() {
    let app = router(state(None));

    for host in ["evil.example", "localhost.evil.example"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/info")
                    .header(HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "accepted {host}");
        assert_eq!(json_body(response).await["_tag"], "ForbiddenError");
    }

    for host in ["127.0.0.1:4096", "localhost:4096", "[::1]:4096"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/info")
                    .header(HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "rejected {host}");
    }
}

#[tokio::test]
async fn location_is_a_bare_public_info_value() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .uri("/api/location")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert!(body["directory"].is_string());
    assert!(body["project"]["id"].as_str().unwrap().starts_with("prj_"));
    assert!(body["project"]["canonical"].is_string());
    assert!(body.get("location").is_none());
    assert!(body.get("data").is_none());
}

#[tokio::test]
async fn location_honours_the_query_and_rejects_missing_directories() {
    let app = router(state(None));
    let directory = tempfile::tempdir().unwrap();
    let uri = format!(
        "/api/location?location%5Bdirectory%5D={}",
        directory.path().to_string_lossy().replace('\\', "%5C")
    );
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(
        body["directory"].as_str().unwrap(),
        directory.path().to_string_lossy()
    );

    let missing = tempfile::tempdir().unwrap().path().join("gone");
    let uri = format!(
        "/api/location?location%5Bdirectory%5D={}",
        missing.to_string_lossy().replace('\\', "%5C")
    );
    let response = app
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = json_body(response).await;
    assert_eq!(body["_tag"], "LocationNotFoundError");
    assert!(body["location"]["directory"].is_string());
}

#[tokio::test]
async fn sse_first_frame_is_connected_and_live_events_follow() {
    let state = state(None);
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/event")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    let mut body = response.into_body();

    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = String::from_utf8(first.into_data().unwrap().to_vec()).unwrap();
    assert!(first.starts_with("data: "), "unexpected frame: {first:?}");
    assert!(first.contains("\"type\":\"server.connected\""));
    assert!(!first.contains("\"created\""));

    state.publish(EventEnvelope::now("test.event", json!({"ok": true})));
    let second = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let second = String::from_utf8(second.into_data().unwrap().to_vec()).unwrap();
    assert!(
        second.contains("\"type\":\"test.event\""),
        "unexpected: {second:?}"
    );
    assert!(second.contains("\"created\""));
}

#[tokio::test]
async fn sse_filters_live_events_by_type() {
    let state = state(None);
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/event?types=test.keep&types=test.other,test.comma")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = String::from_utf8(first.into_data().unwrap().to_vec()).unwrap();
    assert!(first.contains("\"type\":\"server.connected\""));

    state.publish(EventEnvelope::now("test.drop", json!({})));
    state.publish(EventEnvelope::now("test.keep", json!({})));
    state.publish(EventEnvelope::now("test.other", json!({})));
    state.publish(EventEnvelope::now("test.comma", json!({})));

    let mut types = Vec::new();
    for _ in 0..3 {
        let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let text = String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap();
        let value: Value =
            serde_json::from_str(text.strip_prefix("data: ").expect("data frame").trim_end())
                .unwrap();
        types.push(value["type"].as_str().unwrap().to_owned());
    }
    assert_eq!(types, vec!["test.keep", "test.other", "test.comma"]);
}

#[tokio::test]
async fn sse_overflow_ends_the_stream() {
    let state = state(None);
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .uri("/api/event")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();

    // Drain the mandatory first frame, then overflow the 4096-slot broadcast
    // backlog without polling: the subscriber must be closed, not resynced.
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8(first.into_data().unwrap().to_vec())
            .unwrap()
            .contains("\"type\":\"server.connected\"")
    );
    for index in 0..5000 {
        state.publish(EventEnvelope::now("test.flood", json!(index)));
    }

    let next = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap();
    assert!(next.is_none(), "lagged stream must end");
}

#[tokio::test]
async fn pairing_requires_auth_and_hands_out_a_session_token() {
    let app = router(state(Some("secret")));

    let anonymous = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);

    let pair = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair")
                .header(
                    AUTHORIZATION,
                    format!("Basic {}", BASE64.encode("opencode:secret")),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pair.status(), StatusCode::OK);
    let body = json_body(pair).await;
    let code = body["code"].as_str().unwrap().to_owned();
    assert_eq!(body["expires_in"], 300);

    let connect = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/auth/connect/{code}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(connect.status(), StatusCode::OK);
    let body = json_body(connect).await;
    let token = body["token"].as_str().unwrap().to_owned();
    assert_ne!(token, BASE64.encode("opencode:secret"));
    assert!(oc_server::session_token::verify("secret", &token));

    // Session tokens authenticate anywhere the password does: query and Basic.
    let via_query = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/info?auth_token={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(via_query.status(), StatusCode::OK);

    let via_basic = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .header(
                    AUTHORIZATION,
                    format!("Basic {}", BASE64.encode(format!("opencode:{token}"))),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(via_basic.status(), StatusCode::OK);

    let replay = app
        .oneshot(
            Request::builder()
                .uri(format!("/auth/connect/{code}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pairing_without_a_password_is_unchanged() {
    let app = router(state(None));

    let pair = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pair.status(), StatusCode::OK);
    let code = json_body(pair).await["code"].as_str().unwrap().to_owned();

    let connect = app
        .oneshot(
            Request::builder()
                .uri(format!("/auth/connect/{code}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(connect.status(), StatusCode::OK);
    assert_eq!(json_body(connect).await["token"], "");
}

#[tokio::test]
async fn html_pairing_sets_origin_bound_cookie() {
    let app = router(state(Some("secret")).with_port(4096));

    let pair = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/pair")
                .header(
                    AUTHORIZATION,
                    format!("Basic {}", BASE64.encode("opencode:secret")),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pair.status(), StatusCode::OK);
    let code = json_body(pair).await["code"].as_str().unwrap().to_owned();

    let connect = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/auth/connect/{code}"))
                .header(ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(connect.status(), StatusCode::FOUND);
    assert_eq!(connect.headers().get(LOCATION).unwrap(), "/");
    let set_cookie = connect.headers().get(SET_COOKIE).unwrap().to_str().unwrap();
    let cookie = set_cookie.split(';').next().unwrap().to_owned();
    assert!(cookie.starts_with("opencode_session_4096="));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));

    let authorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .header(COOKIE, &cookie)
                .header(ORIGIN, "http://127.0.0.1:4096")
                .header(HOST, "127.0.0.1:4096")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authorized.status(), StatusCode::OK);

    let cross_origin = app
        .oneshot(
            Request::builder()
                .uri("/api/info")
                .header(COOKIE, cookie)
                .header(ORIGIN, "http://evil.example")
                .header(HOST, "127.0.0.1:4096")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_origin.status(), StatusCode::UNAUTHORIZED);
}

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

/// Variant-only selection changes must not emit duplicate durable events.
#[tokio::test]
async fn model_variant_selection_dedups_unchanged_effective_selection() {
    use std::sync::Arc;

    use axum::http::Method;
    use oc_store::{NewSession, Store};
    use oc_types::now_millis;

    async fn post_model(app: &axum::Router, sid: &str, body: Value) -> StatusCode {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/session/{sid}/model"))
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        response.status()
    }

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path().join("data.sqlite")).await.unwrap());
    let state = state(None).with_store(store.clone());
    let app = router(state);

    let sid = format!("ses_dedup_{}", now_millis());
    store
        .create_session(NewSession {
            id: sid.clone(),
            parent_id: None,
            project_id: "prj_test".to_owned(),
            directory: dir.path().to_string_lossy().into_owned(),
            title: None,
            agent: None,
            model: Some(json!({"id": "x", "providerID": "p", "variant": "high"})),
            metadata: None,
            permissions: None,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    // Real switches: high -> max and max -> default each emit one event.
    for body in [
        json!({"model": {"id": "x", "providerID": "p", "variant": "max"}}),
        json!({"model": {"id": "x", "providerID": "p", "variant": "default"}}),
    ] {
        assert_eq!(post_model(&app, &sid, body).await, StatusCode::NO_CONTENT);
    }
    // Repeats of the same effective selection still persist the explicit
    // client choice but emit no event: "default", absent and "" are equal.
    for body in [
        json!({"model": {"id": "x", "providerID": "p", "variant": "default"}}),
        json!({"model": {"id": "x", "providerID": "p", "variant": "DEFAULT"}}),
        json!({"model": {"id": "x", "providerID": "p"}}),
        json!({"model": {"id": "x", "providerID": "p", "variant": ""}}),
    ] {
        assert_eq!(post_model(&app, &sid, body).await, StatusCode::NO_CONTENT);
    }

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/session/{sid}/log?after=0"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let selected: Vec<Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|event: &Value| event["type"] == "session.model.selected")
        .collect();
    assert_eq!(selected.len(), 2, "only the two real switches should emit");

    // Repeats of the same effective selection canonicalize "default" / "" /
    // absent to an omitted variant (`None`) without emitting duplicate events.
    let session = store.get_session(&sid).await.unwrap().unwrap();
    assert!(session["model"].get("variant").is_none());
}

#[tokio::test]
async fn model_refresh_route_is_registered() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/model/refresh")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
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
/// hashed asset. Overrides of `OC_WEB_DIST` are ignored because `state()`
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
async fn unknown_api_and_spa_fallbacks_are_distinct() {
    let app = router(state(None));

    let api = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(api.status(), StatusCode::NOT_FOUND);
    let body = json_body(api).await;
    assert_eq!(body["_tag"], "NotFoundError");

    let page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        page.headers().get(CONTENT_TYPE).unwrap(),
        "text/plain; charset=utf-8"
    );

    let method = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/settings")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(method.status(), StatusCode::METHOD_NOT_ALLOWED);
}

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
    assert!(
        !compressed.headers().contains_key("content-length"),
        "the layer must drop the identity content-length when compressing"
    );
    let body = to_bytes(compressed.into_body(), 1 << 20).await.unwrap();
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

/// SSE must never be compressed or buffered, even when the client offers gzip:
/// the compression layer wraps only the static fallback router.
#[tokio::test]
async fn sse_is_never_compressed() {
    let response = router(state(None))
        .oneshot(
            Request::builder()
                .uri("/api/event")
                .header(ACCEPT_ENCODING, "gzip, br")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    assert!(
        !response.headers().contains_key(CONTENT_ENCODING),
        "SSE must stay uncompressed at the HTTP layer"
    );
    assert_eq!(
        response.headers().get("cache-control").unwrap(),
        "no-cache, no-transform"
    );

    let mut body = response.into_body();
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = first.into_data().unwrap();
    let first = String::from_utf8_lossy(&first);
    assert!(
        first.contains("\"type\":\"server.connected\""),
        "unexpected first frame: {first:?}"
    );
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
async fn loopback_unauthenticated_rejects_cross_site_state_mutations() {
    let app = router(state(None));

    for (origin, sec_fetch_site) in [
        (Some("http://evil.example"), None),
        (Some("null"), None),
        (None, Some("cross-site")),
    ] {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/session")
            .header(HOST, "127.0.0.1:4096")
            .header(CONTENT_TYPE, "application/json");
        if let Some(orig) = origin {
            builder = builder.header(ORIGIN, orig);
        }
        if let Some(site) = sec_fetch_site {
            builder = builder.header("sec-fetch-site", site);
        }
        let resp = app
            .clone()
            .oneshot(builder.body(Body::from("{}")).unwrap())
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for origin={origin:?} site={sec_fetch_site:?}"
        );
    }

    for origin in ["http://localhost:5173", "tauri://localhost"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/session")
                    .header(HOST, "127.0.0.1:4096")
                    .header(ORIGIN, origin)
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "trusted loopback/desktop origin {origin} must not be rejected"
        );
    }
}

#[tokio::test]
async fn agent_route_redacts_secret_headers_and_empty_parent_id_lists_all() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("opencode.json");
    std::fs::write(
        &cfg_path,
        json!({
            "agents": {
                "custom-secret": {
                    "mode": "subagent",
                    "description": "Custom",
                    "request": {
                        "headers": {
                            "Authorization": "Bearer super-secret-jwt",
                            "X-Api-Key": "sk-test-secret",
                            "X-Custom-Header": "public-value"
                        }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = oc_config::ConfigService::load(oc_config::LoadOptions::new(dir.path())).unwrap();
    let store = std::sync::Arc::new(oc_store::Store::open_memory().await.unwrap());
    let now = oc_types::now_millis();
    store
        .create_session(oc_store::NewSession {
            id: "ses_list_all_1".to_owned(),
            parent_id: None,
            project_id: "prj_1".to_owned(),
            directory: dir.path().to_string_lossy().into_owned(),
            title: Some("root".to_owned()),
            agent: Some("engineer".to_owned()),
            model: None,
            metadata: None,
            permissions: None,
            time_created: now,
        })
        .await
        .unwrap();
    let app = router(
        state(None)
            .with_config(std::sync::Arc::new(config))
            .with_store(store),
    );

    let one = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/agent/custom-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(one.status(), StatusCode::OK);
    let body = json_body(one).await;
    let headers = &body["data"]["request"]["headers"];
    assert_eq!(headers["Authorization"], "[REDACTED]");
    assert_eq!(headers["X-Api-Key"], "[REDACTED]");
    assert_eq!(headers["X-Custom-Header"], "public-value");

    let list = app
        .oneshot(
            Request::builder()
                .uri("/api/session?parentID=")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let list_body = json_body(list).await;
    assert_eq!(list_body["data"].as_array().unwrap().len(), 1);
}

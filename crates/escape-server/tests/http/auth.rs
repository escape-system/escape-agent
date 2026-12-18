use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN, WWW_AUTHENTICATE};
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use escape_server::router;
use tower::ServiceExt;

use crate::support::{json_body, state};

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

    let token = BASE64.encode("escape:secret");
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

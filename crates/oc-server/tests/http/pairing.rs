use axum::body::Body;
use axum::http::header::{ACCEPT, AUTHORIZATION, COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE};
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use oc_server::router;
use tower::ServiceExt;

use crate::support::{json_body, state};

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

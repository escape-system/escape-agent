
#[tokio::test]
async fn http_413_is_not_retried_and_reports_body_size_and_media_parts() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::http::{StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;

    use crate::client::LlmClient;
    use crate::client::transport::SendTarget;
    use crate::error::LlmError;
    use crate::event::Timeouts;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    let app = Router::new().route(
        "/chat/completions",
        post(move |request: Request| {
            hits_cb.fetch_add(1, Ordering::SeqCst);
            async move {
                // Read the upload before answering. Closing while the client is
                // still writing a multi-megabyte body turns the 413 into a
                // transport reset on Windows, and the client then retries.
                let _ = to_bytes(request.into_body(), 4 * 1024 * 1024).await;
                Response::builder()
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from("Request body too large"))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = LlmClient::new().unwrap();
    let body = Bytes::from(vec![b'a'; 2 * 1024 * 1024]);
    let err = client
        .send(
            &format!("http://{addr}/chat/completions"),
            body.clone(),
            &[],
            &Timeouts::default(),
            None,
            Some(SendTarget {
                provider_id: "malibu",
                model_id: "deepseek-v4.1-flash-1214",
                cred_slot: "default",
                est_tokens: 100,
                est_cost_usd: 0.0,
                credential_id: None,
                body_bytes: body.len(),
                media_parts: 3,
                media_b64_bytes: 1_500_000,
            }),
        )
        .await
        .unwrap_err();
    server.abort();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    match err {
        LlmError::Http {
            status: 413,
            message,
            ..
        } => {
            assert!(
                message.contains("request body: 2.00 MiB, media parts: 3"),
                "{message}"
            );
        }
        other => panic!("expected enriched HTTP 413, got {other:?}"),
    }
}

#[tokio::test]
async fn retries_once_over_http1_on_transport_reset_even_with_single_attempt_policy() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use crate::client::LlmClient;
    use crate::event::Timeouts;
    use crate::retry::RetryPolicy;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let n = hits_cb.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            if n == 0 {
                // Drop the connection immediately without writing response headers.
                drop(socket);
            } else {
                let resp = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 14\r\nconnection: close\r\n\r\ndata: [DONE]\n\n";
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        }
    });

    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::single_attempt());
    let resp = client
        .send(
            &format!("http://{addr}/chat/completions"),
            Bytes::from_static(b"{\"ok\":true}"),
            &[],
            &Timeouts::default(),
            None,
            None,
        )
        .await
        .expect("single fresh HTTP/1.1 retry should recover from dropped connection");
    assert!(resp.status().is_success());
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    server.abort();
}

#[test]
fn prefers_http1_for_malibu_and_formats_nested_error_chains() {
    use std::fmt;

    use super::transport::{format_error_chain, should_prefer_http1};

    #[derive(Debug)]
    struct Inner;
    impl fmt::Display for Inner {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("connection reset by peer")
        }
    }
    impl std::error::Error for Inner {}

    #[derive(Debug)]
    struct Outer(Inner);
    impl fmt::Display for Outer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("error sending request")
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    assert!(should_prefer_http1(
        "https://api.malibu.tech/v1/chat/completions"
    ));
    assert!(should_prefer_http1(
        "https://edge.malibu.tech/v1/chat/completions"
    ));
    assert!(!should_prefer_http1(
        "https://api.malibu.tech.evil.example/v1"
    ));
    assert!(!should_prefer_http1(
        "https://api.openai.com/v1/chat/completions"
    ));

    let formatted = format_error_chain(&Outer(Inner));
    assert!(formatted.contains("error sending request"), "{formatted}");
    assert!(
        formatted.contains("connection reset by peer"),
        "{formatted}"
    );
}

#[tokio::test]
async fn retries_once_under_single_attempt_on_body_read_error() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;

    use crate::client::LlmClient;
    use crate::event::Timeouts;
    use crate::retry::RetryPolicy;

    let body_read_hits = Arc::new(AtomicUsize::new(0));
    let br_cb = Arc::clone(&body_read_hits);
    let app = Router::new().route(
        "/body-read",
        post(move || {
            let n = br_cb.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            r#"{"error":{"type":"invalid_request_error","message":"Could not read request body"}}"#,
                        ))
                        .unwrap()
                } else {
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from("data: [DONE]\n\n"))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::single_attempt());
    let resp = client
        .send(
            &format!("http://{addr}/body-read"),
            Bytes::from_static(b"{\"ok\":true}"),
            &[],
            &Timeouts::default(),
            None,
            None,
        )
        .await
        .expect("fresh HTTP/1.1 retry should succeed even under single_attempt");
    server.abort();
    assert!(resp.status().is_success());
    assert_eq!(body_read_hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn enriches_413_with_body_and_media_counts_without_retry() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::http::{StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;

    use super::transport::SendTarget;
    use crate::client::LlmClient;
    use crate::error::LlmError;
    use crate::event::Timeouts;
    use crate::retry::RetryPolicy;

    let too_large_hits = Arc::new(AtomicUsize::new(0));
    let tl_cb = Arc::clone(&too_large_hits);
    let app = Router::new().route(
        "/too-large",
        post(move |request: Request| {
            tl_cb.fetch_add(1, Ordering::SeqCst);
            async move {
                // Drain the upload before answering so Windows does not reset
                // the socket while the client is still writing.
                let _ = to_bytes(request.into_body(), 1024 * 1024).await;
                Response::builder()
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from("payload too large"))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::single_attempt());
    let err = client
        .send(
            &format!("http://{addr}/too-large"),
            Bytes::from(vec![b'x'; 2048]),
            &[],
            &Timeouts::default(),
            None,
            Some(SendTarget {
                provider_id: "malibu",
                model_id: "deepseek-v4.1-flash-1214",
                cred_slot: "default",
                est_tokens: 100,
                est_cost_usd: 0.0,
                credential_id: None,
                body_bytes: 2048,
                media_parts: 3,
                media_b64_bytes: 1024,
            }),
        )
        .await
        .unwrap_err();
    server.abort();
    assert_eq!(too_large_hits.load(Ordering::SeqCst), 1);
    match err {
        LlmError::Http {
            status: 413,
            message,
            ..
        } => {
            assert!(message.contains("payload too large"), "{message}");
            assert!(message.contains("media parts: 3"), "{message}");
            assert!(message.contains("request body:"), "{message}");
        }
        other => panic!("expected enriched HTTP 413, got {other:?}"),
    }
}

#[test]
fn request_id_is_capped_and_strips_control_chars() {
    use axum::http::{HeaderMap, HeaderValue};

    use super::transport::{MAX_REQUEST_ID_CHARS, extract_request_id};

    let mut headers = HeaderMap::new();
    let long = format!("req_{}", "a".repeat(200));
    headers.insert("x-request-id", HeaderValue::from_str(&long).unwrap());
    let id = extract_request_id(&headers).expect("id");
    assert_eq!(id.chars().count(), MAX_REQUEST_ID_CHARS);
    assert!(id.starts_with("req_"));

    let mut fallback = HeaderMap::new();
    fallback.insert("request-id", HeaderValue::from_static("fallback-id-42"));
    assert_eq!(
        extract_request_id(&fallback).as_deref(),
        Some("fallback-id-42")
    );
}

#[tokio::test]
async fn read_text_limited_and_prefix_enforce_byte_caps() {
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;

    use super::transport::{read_text_limited, read_text_prefix};
    use crate::error::LlmError;

    let app = Router::new()
        .route("/big", get(|| async { Body::from(vec![b'a'; 128]) }))
        .route(
            "/chunked-big",
            get(|| async {
                let chunks =
                    (0..10).map(|_| Ok::<_, std::io::Error>(Bytes::from_static(&[b'b'; 20])));
                Body::from_stream(stream::iter(chunks))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let http = reqwest::Client::new();
    let resp = http.get(format!("http://{addr}/big")).send().await.unwrap();
    let err = read_text_limited(resp, 64, "https://user:pass@example.com/big?key=secret")
        .await
        .unwrap_err();
    assert!(matches!(err, LlmError::InvalidRequest { .. }), "{err}");
    assert!(!err.to_string().contains("secret"), "{err}");
    assert!(!err.to_string().contains("pass"), "{err}");

    let resp2 = http
        .get(format!("http://{addr}/chunked-big"))
        .send()
        .await
        .unwrap();
    let err2 = read_text_limited(resp2, 64, "https://example.com/chunked")
        .await
        .unwrap_err();
    assert!(matches!(err2, LlmError::InvalidRequest { .. }), "{err2}");

    let resp3 = http
        .get(format!("http://{addr}/chunked-big"))
        .send()
        .await
        .unwrap();
    let prefix = read_text_prefix(resp3, 50).await;
    assert_eq!(prefix.len(), 50);
    server.abort();
}

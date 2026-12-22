use std::collections::VecDeque;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{self, StreamExt};

use super::stream::{StreamState, into_llm_stream};
use crate::catalog::Protocol;
use crate::event::{LlmEvent, LlmStream};
use crate::protocols::Decoder;
use crate::sse::SseParser;

fn collect_stream(chunks: Vec<&'static str>, protocol: Protocol) -> LlmStream {
    let body = stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<Bytes, reqwest::Error>(Bytes::from_static(chunk.as_bytes()))),
    );
    into_llm_stream(StreamState {
        body: Box::pin(body),
        parser: SseParser::new(),
        decoder: Decoder::new(protocol),
        pending: VecDeque::new(),
        chunk_timeout: Duration::from_secs(5),
        deadline: None,
        finished: false,
        capture_body_model: false,
        requested_model: String::new(),
        served_model_emitted: false,
    })
}

#[tokio::test]
async fn premature_eof_without_completion_emits_provider_error_not_stop() {
    let mut s = collect_stream(
        vec!["data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n"],
        Protocol::OpenAiChat,
    );
    let mut events = Vec::new();
    while let Some(ev) = s.next().await {
        events.push(ev);
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, LlmEvent::Finish { .. })),
        "unexpected Finish on premature EOF: {events:?}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::ProviderError { message } if message.contains("closed before completion")
    )));
}

#[tokio::test]
async fn eof_after_finish_reason_without_done_marker_still_completes() {
    let mut s = collect_stream(
        vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        ],
        Protocol::OpenAiChat,
    );
    let mut events = Vec::new();
    while let Some(ev) = s.next().await {
        events.push(ev);
    }
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::Finish { reason, .. } if reason == "stop"
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, LlmEvent::ProviderError { .. }))
    );
}

fn lowercase_headers(headers: Vec<(String, String)>) -> std::collections::BTreeMap<String, String> {
    headers
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect()
}

fn malibu_test_model() -> crate::ResolvedModel {
    use crate::Catalog;
    use crate::registry::{CatalogPipeline, ProviderRegistry};

    let reg = ProviderRegistry::builtin();
    let catalog = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .build()
        .expect("catalog");
    let mut malibu = catalog
        .resolve("malibu/deepseek-v4.1-flash-1214")
        .expect("malibu resolves");
    malibu.base_url = "https://api.malibu.example/v1".to_owned();
    malibu
}

#[tokio::test]
async fn resolve_headers_protects_framing_headers_and_scopes_opencode_affinity() {
    use crate::client::LlmClient;
    use crate::event::LlmRequest;

    let client = LlmClient::new().expect("client");
    let malibu = malibu_test_model();
    let mut req = LlmRequest::new(malibu.clone());
    req.options.cache_key = Some("ses_secret_affinity".to_owned());
    for (k, v) in [
        ("Content-Type", "text/plain"),
        ("content-length", "1"),
        ("Content-Encoding", "gzip"),
        ("ACCEPT-ENCODING", "br"),
        ("x-custom-ok", "yes"),
    ] {
        req.options.headers.insert(k.to_owned(), v.to_owned());
    }

    let map = lowercase_headers(
        client
            .resolve_headers(&req, &malibu)
            .await
            .expect("headers"),
    );
    for reserved in [
        "content-type",
        "content-length",
        "content-encoding",
        "accept-encoding",
        "x-session-affinity",
        "x-opencode-session-id",
        "x-opencode-session",
    ] {
        assert!(!map.contains_key(reserved), "unexpected header {reserved}");
    }
    assert_eq!(map.get("x-custom-ok").map(String::as_str), Some("yes"));

    let mut opencode_host = malibu.clone();
    opencode_host.base_url = "https://api.opencode.ai/v1".to_owned();
    let opencode_map = lowercase_headers(
        client
            .resolve_headers(&req, &opencode_host)
            .await
            .expect("opencode headers"),
    );
    for key in [
        "x-session-affinity",
        "x-opencode-session-id",
        "x-opencode-session",
    ] {
        assert_eq!(
            opencode_map.get(key).map(String::as_str),
            Some("ses_secret_affinity")
        );
    }

    let mut go_model = malibu.clone();
    go_model.provider.id = "opencode-go".to_owned();
    go_model.base_url = "http://127.0.0.1:9999/v1".to_owned();
    let go_headers = client
        .resolve_headers(&req, &go_model)
        .await
        .expect("go headers");
    assert!(
        go_headers
            .iter()
            .any(|(k, v)| k == "x-opencode-session" && v == "ses_secret_affinity")
    );

    for spoof in [
        "https://evilopencode.ai/v1",
        "https://opencode.ai.evil.example/v1",
        "https://user:opencode.ai@evil.example/v1",
    ] {
        let mut spoof_model = malibu.clone();
        spoof_model.base_url = spoof.to_owned();
        let headers = client
            .resolve_headers(&req, &spoof_model)
            .await
            .expect("headers");
        assert!(
            !headers
                .iter()
                .any(|(k, _)| k.starts_with("x-opencode-") || k == "x-session-affinity"),
            "leaked affinity header to {spoof}: {headers:?}"
        );
    }
}

#[tokio::test]
async fn send_does_not_let_custom_headers_override_framing_headers_over_http() {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;

    use crate::client::LlmClient;
    use crate::event::Timeouts;

    let seen = Arc::new(Mutex::new(None::<(String, String, Option<String>)>));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let ct = headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let ae = headers
                .get(header::ACCEPT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let ce = headers
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            *seen_cb.lock().unwrap() = Some((ct, ae, ce));
            async move {
                assert_eq!(body.as_ref(), b"{\"ok\":true}");
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from("data: [DONE]\n\n"))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = LlmClient::new().unwrap();
    let custom = vec![
        ("Content-Type".to_owned(), "text/plain".to_owned()),
        ("Content-Length".to_owned(), "1".to_owned()),
        ("Content-Encoding".to_owned(), "gzip".to_owned()),
        ("Accept-Encoding".to_owned(), "br".to_owned()),
    ];
    let resp = client
        .send(
            &format!("http://{addr}/chat/completions"),
            Bytes::from_static(b"{\"ok\":true}"),
            &custom,
            &Timeouts::default(),
            None,
            None,
        )
        .await
        .expect("http ok");
    assert!(resp.status().is_success());
    server.abort();

    let (ct, ae, ce) = seen.lock().unwrap().clone().expect("captured headers");
    assert_eq!(ct, "application/json");
    assert_eq!(ae, "identity");
    assert_eq!(ce, None);
}

#[tokio::test]
async fn retries_once_over_http1_on_body_read_error_and_enriches_persistent_failure() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;

    use crate::client::LlmClient;
    use crate::error::LlmError;
    use crate::event::Timeouts;

    // Case 1: first request fails with 400 "Could not read request body", retry succeeds.
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let n = hits_cb.fetch_add(1, Ordering::SeqCst);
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

    let client = LlmClient::new().unwrap();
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
        .expect("second attempt over HTTP/1.1 should succeed");
    assert!(resp.status().is_success());
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    server.abort();

    // Case 2: persistent 400 stops after exactly 1 retry and reports body size.
    let fail_hits = Arc::new(AtomicUsize::new(0));
    let fail_cb = Arc::clone(&fail_hits);
    let fail_app = Router::new().route(
        "/chat/completions",
        post(move || {
            fail_cb.fetch_add(1, Ordering::SeqCst);
            async move {
                Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"error":{"type":"invalid_request_error","message":"Could not read request body"}}"#,
                    ))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, fail_app).await.unwrap() });

    let err = client
        .send(
            &format!("http://{addr}/chat/completions"),
            Bytes::from_static(b"{\"ok\":true}"),
            &[],
            &Timeouts::default(),
            None,
            None,
        )
        .await
        .unwrap_err();
    server.abort();
    assert_eq!(fail_hits.load(Ordering::SeqCst), 2);
    match err {
        LlmError::Http {
            status: 400,
            message,
            ..
        } => {
            assert!(message.contains("Could not read request body"), "{message}");
            assert!(message.contains("request body:"), "{message}");
        }
        other => panic!("expected enriched HTTP 400, got {other:?}"),
    }
}

#[test]
fn should_prefer_http1_matches_only_malibu_hosts() {
    use super::transport::should_prefer_http1;

    assert!(should_prefer_http1(
        "https://api.malibu.tech/v1/chat/completions"
    ));
    assert!(should_prefer_http1(
        "https://EDGE.MALIBU.TECH/v1/chat/completions"
    ));
    assert!(!should_prefer_http1(
        "https://api.malibu.tech.evil.example/v1/chat/completions"
    ));
    assert!(!should_prefer_http1(
        "https://evilmalibu.tech/v1/chat/completions"
    ));
    assert!(!should_prefer_http1(
        "https://api.openai.com/v1/chat/completions"
    ));
}

#[test]
fn format_error_chain_preserves_nested_source_causes() {
    use std::fmt;

    use super::transport::format_error_chain;

    #[derive(Debug)]
    struct Inner(&'static str);
    impl fmt::Display for Inner {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Inner {}

    #[derive(Debug)]
    struct Outer {
        msg: &'static str,
        source: Inner,
    }
    impl fmt::Display for Outer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.msg)
        }
    }
    impl std::error::Error for Outer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.source)
        }
    }

    let err = Outer {
        msg: "error sending request for url (https://api.malibu.tech/v1/chat/completions)",
        source: Inner("connection reset by peer"),
    };
    let chain = format_error_chain(&err);
    assert!(chain.contains("error sending request"), "{chain}");
    assert!(chain.contains("connection reset by peer"), "{chain}");
}

#[tokio::test]
async fn http_413_is_not_retried_and_reports_body_size_and_media_parts() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::Body;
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
        post(move || {
            hits_cb.fetch_add(1, Ordering::SeqCst);
            async move {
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
    use axum::body::Body;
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
        post(move || {
            tl_cb.fetch_add(1, Ordering::SeqCst);
            async move {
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

#[tokio::test]
async fn openrouter_mandatory_reasoning_retries_once_with_low_and_parses_retry_after() {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::Body;
    use axum::http::{StatusCode, header};
    use axum::response::Response;
    use axum::routing::post;
    use serde_json::{Value, json};

    use crate::Catalog;
    use crate::client::LlmClient;
    use crate::event::{LlmMessage, LlmOptions, LlmRequest};
    use crate::registry::{CatalogPipeline, ProviderRegistry};
    use crate::retry::RetryPolicy;

    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |body: Bytes| {
                let seen_inner = Arc::clone(&seen_cb);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap();
                    seen_inner.lock().unwrap().push(parsed.clone());
                    let disabled = parsed.pointer("/reasoning/enabled") == Some(&json!(false))
                        || parsed.get("reasoning_effort") == Some(&json!("none"));
                    if disabled {
                        return Response::builder()
                            .status(StatusCode::BAD_REQUEST)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from(
                                json!({
                                    "error": {
                                        "message": "Reasoning is mandatory for this endpoint and cannot be disabled."
                                    }
                                })
                                .to_string(),
                            ))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                        ))
                        .unwrap()
                }
            }),
        )
        .route(
            "/meta-429/chat/completions",
            post(|| async {
                Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "error": {
                                "message": "Rate limit exceeded",
                                "metadata": { "retry_after_seconds": 7.5 }
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let reg = ProviderRegistry::builtin();
    let catalog = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .build()
        .unwrap();
    let mut model = catalog
        .resolve("openrouter/anthropic/claude-sonnet-4-5")
        .unwrap_or_else(|_| {
            let mut fallback = malibu_test_model();
            fallback.provider.id = "openrouter".to_owned();
            fallback
        });
    model.base_url = format!("http://{addr}/v1");
    let mut settings = serde_json::Map::new();
    settings.insert("reasoning".to_owned(), json!({"enabled": false}));
    model.variant = Some(crate::Variant {
        id: "none".to_owned(),
        settings: Some(Arc::new(settings)),
        headers: None,
        body: None,
    });

    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::single_attempt());
    let mut stream = client
        .stream(LlmRequest {
            model: model.clone(),
            system: Vec::new(),
            messages: vec![LlmMessage::user("hi")],
            tools: Vec::new(),
            options: LlmOptions {
                api_key: Some("sk-test".to_owned()),
                ..LlmOptions::default()
            },
        })
        .await
        .expect("retry with reasoning.effort=low should succeed");
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "ok");
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0]["reasoning"], json!({"enabled": false}));
    assert_eq!(captured[1]["reasoning"], json!({"effort": "low"}));

    // Verify error.metadata.retry_after_seconds propagates onto LlmError::Http.
    model.base_url = format!("http://{addr}/meta-429");
    let err = client
        .stream(LlmRequest {
            model,
            system: Vec::new(),
            messages: vec![LlmMessage::user("hi")],
            tools: Vec::new(),
            options: LlmOptions {
                api_key: Some("sk-test".to_owned()),
                ..LlmOptions::default()
            },
        })
        .await
        .err()
        .expect("429 expected");
    assert_eq!(err.retry_after_ms(), Some(7_500));
    server.abort();
}

#[test]
fn strip_replayed_reasoning_items_removes_reasoning_and_encrypted_content() {
    use serde_json::json;

    use super::strip_replayed_reasoning_items;

    let mut body = json!({
        "model": "gpt-5",
        "input": [
            {"type": "reasoning", "id": "rs_1", "encrypted_content": "cipher"},
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "function_call", "call_id": "c1", "encrypted_content": "stale"}
        ]
    });
    assert!(strip_replayed_reasoning_items(&mut body));
    let items = body["input"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "message");
    assert!(items[1].get("encrypted_content").is_none());
    assert!(!strip_replayed_reasoning_items(&mut body));
}

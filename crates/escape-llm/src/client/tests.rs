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

use axum::Router;
use axum::http::header::HeaderName;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use escape_llm::{
    Catalog, LlmClient, LlmEvent, LlmMessage, LlmRequest, extract_rate_limit, parse_reset_timestamp,
};
use futures_util::StreamExt;
use serde_json::json;

use crate::spawn_mock_server;

#[test]
fn parses_reset_durations_and_rfc3339() {
    let now = 1_700_000_000_000_i64;
    assert_eq!(parse_reset_timestamp("1m30s", now), Some(now + 90_000));
    assert_eq!(parse_reset_timestamp("250ms", now), Some(now + 250));
    assert_eq!(
        parse_reset_timestamp("2026-11-14T00:00:00Z", now),
        Some(1_794_614_400_000)
    );
    assert_eq!(
        parse_reset_timestamp("2026-11-14T03:00:00+03:00", now),
        Some(1_794_614_400_000)
    );
}

#[test]
fn extracts_openai_and_anthropic_rate_limit_headers() {
    let mut oa_headers = HeaderMap::new();
    oa_headers.insert(
        HeaderName::from_static("x-ratelimit-limit-requests"),
        HeaderValue::from_static("500"),
    );
    oa_headers.insert(
        HeaderName::from_static("x-ratelimit-remaining-requests"),
        HeaderValue::from_static("498"),
    );
    oa_headers.insert(
        HeaderName::from_static("x-ratelimit-reset-requests"),
        HeaderValue::from_static("12s"),
    );
    let oa = extract_rate_limit("openai", "gpt-5", 200, &oa_headers, 1_000).unwrap();
    assert_eq!(oa.requests_limit, Some(500));
    assert_eq!(oa.requests_remaining, Some(498));
    assert_eq!(oa.requests_reset_at_ms, Some(13_000));

    let mut ant_headers = HeaderMap::new();
    ant_headers.insert(
        HeaderName::from_static("anthropic-ratelimit-tokens-limit"),
        HeaderValue::from_static("40000"),
    );
    ant_headers.insert(
        HeaderName::from_static("anthropic-ratelimit-tokens-remaining"),
        HeaderValue::from_static("32100"),
    );
    ant_headers.insert(
        HeaderName::from_static("anthropic-ratelimit-tokens-reset"),
        HeaderValue::from_static("2026-11-14T00:00:00Z"),
    );
    let ant = extract_rate_limit("anthropic", "claude-sonnet-4", 200, &ant_headers, 1_000).unwrap();
    assert_eq!(ant.tokens_limit, Some(40_000));
    assert_eq!(ant.tokens_remaining, Some(32_100));
    assert_eq!(ant.tokens_reset_at_ms, Some(1_794_614_400_000));
}

#[tokio::test]
async fn llm_client_captures_rate_limit_headers_from_stream_responses() {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .header("x-ratelimit-limit-requests", "100")
                .header("x-ratelimit-remaining-requests", "99")
                .header("x-ratelimit-limit-tokens", "200000")
                .header("x-ratelimit-remaining-tokens", "199500")
                .body(body.to_owned())
                .unwrap()
                .into_response()
        }),
    );
    let base = spawn_mock_server(app).await;
    let catalog_json = serde_json::to_string(&json!({
        "opencode-go": {
            "id": "opencode-go",
            "name": "OpenCode Go",
            "env": ["OPENCODE_API_KEY"],
            "models": {
                "glm-5": {
                    "id": "glm-5",
                    "type": "chat",
                    "name": "GLM-5",
                    "limit": { "context": 131_072, "output": 8192 },
                    "api": {
                        "chat-completions": {
                            "base_url": format!("{base}/v1"),
                            "sdk": { "opencodeai": "@opencode/ai/providers/openai-compatible" }
                        }
                    }
                }
            }
        }
    }))
    .unwrap();
    let catalog = Catalog::from_snapshot(&catalog_json).unwrap();
    let model = catalog.resolve("opencode-go/glm-5").unwrap();

    let client = LlmClient::new().unwrap();
    let mut req = LlmRequest::new(model);
    req.messages = vec![LlmMessage::user("hello")];
    req.options.api_key = Some("test-key".to_owned());
    req.options.max_output_tokens = Some(16);
    let mut stream = client.stream(req).await.unwrap();
    while let Some(ev) = stream.next().await {
        if matches!(ev, LlmEvent::Finish { .. }) {
            break;
        }
    }

    let limits = client.rate_limits();
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0].provider_id, "opencode-go");
    assert_eq!(limits[0].model_id, "glm-5");
    assert_eq!(limits[0].requests_limit, Some(100));
    assert_eq!(limits[0].requests_remaining, Some(99));
    assert_eq!(limits[0].tokens_limit, Some(200_000));
    assert_eq!(limits[0].tokens_remaining, Some(199_500));
}

#[tokio::test]
async fn llm_client_tracks_rate_limits_separately_per_credential_id() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let n = hits_clone.fetch_add(1, Ordering::SeqCst);
            let rem = if n == 0 { "90" } else { "42" };
            async move {
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .header("x-ratelimit-limit-requests", "100")
                    .header("x-ratelimit-remaining-requests", rem)
                    .body(body.to_owned())
                    .unwrap()
                    .into_response()
            }
        }),
    );
    let base = spawn_mock_server(app).await;
    let catalog_json = serde_json::to_string(&json!({
        "anthropic": {
            "id": "anthropic",
            "name": "Anthropic",
            "env": ["ANTHROPIC_API_KEY"],
            "models": {
                "claude-sonnet-4": {
                    "id": "claude-sonnet-4",
                    "type": "chat",
                    "name": "Claude Sonnet 4",
                    "limit": { "context": 200_000, "output": 8192 },
                    "api": {
                        "chat-completions": {
                            "base_url": format!("{base}/v1"),
                            "sdk": { "opencodeai": "@opencode/ai/providers/openai-compatible" }
                        }
                    }
                }
            }
        }
    }))
    .unwrap();
    let catalog = Catalog::from_snapshot(&catalog_json).unwrap();
    let model = catalog.resolve("anthropic/claude-sonnet-4").unwrap();
    let client = LlmClient::new().unwrap();

    for (cred, key) in [("cred_1", "k1"), ("cred_2", "k2")] {
        let mut req = LlmRequest::new(model.clone());
        req.messages = vec![LlmMessage::user("hi")];
        req.options.api_key = Some(key.to_owned());
        req.options.credential_id = Some(cred.to_owned());
        let mut stream = client.stream(req).await.unwrap();
        while let Some(ev) = stream.next().await {
            if matches!(ev, LlmEvent::Finish { .. }) {
                break;
            }
        }
    }

    let limits = client.rate_limits();
    assert_eq!(limits.len(), 2, "{limits:?}");
    let first = limits
        .iter()
        .find(|r| r.credential_id.as_deref() == Some("cred_1"))
        .expect("cred_1 snapshot");
    let second = limits
        .iter()
        .find(|r| r.credential_id.as_deref() == Some("cred_2"))
        .expect("cred_2 snapshot");
    assert_eq!(first.requests_remaining, Some(90));
    assert_eq!(second.requests_remaining, Some(42));
}

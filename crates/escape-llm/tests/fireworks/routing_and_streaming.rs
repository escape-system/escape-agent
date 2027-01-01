use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use bytes::Bytes;
use escape_llm::registry::{CatalogPipeline, ProviderRegistry};
use escape_llm::{
    Catalog, FailureKind, FireworksSignal, LlmClient, LlmEvent, LlmMessage, LlmOptions, LlmRequest,
    MAX_SIGNALS_BATCH, Protocol, SignalValue, classify_provider_message, extract_routing_meta,
    fireworks_control_base_url, is_fireworks_route, resolve_fireworks_base_url,
    sanitize_header_value, send_signals, strip_accounts_prefix, verify_account_id,
};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;

async fn spawn_mock(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn builtin_catalog() -> Catalog {
    let reg = ProviderRegistry::builtin();
    CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .build()
        .expect("catalog")
}

#[test]
fn route_matching_and_us_region_rewrite_guard_against_spoofs() {
    assert!(is_fireworks_route(
        "fireworks-ai",
        "http://127.0.0.1:4000/v1"
    ));
    assert!(is_fireworks_route("fireworks", "http://127.0.0.1:4000/v1"));
    assert!(is_fireworks_route(
        "custom",
        "https://api.fireworks.ai/inference/v1"
    ));
    assert!(is_fireworks_route(
        "custom",
        "https://us.api.fireworks.ai/inference"
    ));
    for spoof in [
        "https://evilfireworks.ai/inference/v1",
        "https://fireworks.ai.evil.example/inference/v1",
        "https://user:fireworks.ai@evil.example/inference/v1",
    ] {
        assert!(
            !is_fireworks_route("custom", spoof),
            "spoof matched: {spoof}"
        );
    }

    let mut us = Map::new();
    us.insert("region".to_owned(), Value::String("us".to_owned()));
    assert_eq!(
        resolve_fireworks_base_url("https://api.fireworks.ai/inference/v1", &us),
        "https://us.api.fireworks.ai/inference/v1"
    );
    assert_eq!(
        resolve_fireworks_base_url("https://api.fireworks.ai/inference", &us),
        "https://us.api.fireworks.ai/inference"
    );
    assert_eq!(
        resolve_fireworks_base_url("http://127.0.0.1:4000/v1", &us),
        "http://127.0.0.1:4000/v1"
    );
    assert_eq!(
        fireworks_control_base_url("https://us.api.fireworks.ai/inference/v1"),
        "https://us.api.fireworks.ai"
    );
    assert_eq!(
        fireworks_control_base_url("https://api.fireworks.ai/inference"),
        "https://api.fireworks.ai"
    );
    assert_eq!(strip_accounts_prefix("accounts/my-acct"), "my-acct");
}

#[test]
fn header_sanitization_and_routing_meta_priority() {
    assert_eq!(
        sanitize_header_value("  ses_123  ").as_deref(),
        Some("ses_123")
    );
    assert_eq!(sanitize_header_value(""), None);
    assert_eq!(sanitize_header_value("bad\nvalue"), None);
    assert_eq!(sanitize_header_value(&"a".repeat(257)), None);

    let mut headers = HeaderMap::new();
    headers.insert(
        "llm_provider-x-firerouter-served-model",
        HeaderValue::from_static("glm-5p3-flash"),
    );
    headers.insert(
        "llm_provider-x-firerouter-trace-id",
        HeaderValue::from_static("tr_litellm"),
    );
    let litellm_meta = extract_routing_meta(&headers).expect("litellm meta");
    assert_eq!(litellm_meta.served_model.as_deref(), Some("glm-5p3-flash"));
    assert_eq!(litellm_meta.trace_id.as_deref(), Some("tr_litellm"));

    headers.insert(
        "x-firerouter-served-model",
        HeaderValue::from_static("claude-opus-5-5"),
    );
    headers.insert(
        "x-firerouter-trace-id",
        HeaderValue::from_static("tr_direct"),
    );
    let direct_meta = extract_routing_meta(&headers).expect("direct meta");
    assert_eq!(direct_meta.served_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(direct_meta.trace_id.as_deref(), Some("tr_direct"));
}

#[test]
fn fireworks_builtin_registers_auto_with_effort_variants_and_classifies_errors() {
    let catalog = builtin_catalog();
    let auto = catalog
        .resolve("fireworks-ai/auto#high")
        .expect("fireworks-ai/auto#high resolves");
    assert_eq!(auto.model_id(), "auto");
    assert_eq!(auto.model.limit.context, 1_048_576);
    assert_eq!(auto.model.limit.output, 131_072);
    assert_eq!(auto.protocol, Protocol::OpenAiChat);
    assert_eq!(
        auto.settings()
            .get("reasoningEffort")
            .and_then(Value::as_str),
        Some("high")
    );
    let variant_ids: Vec<&str> = auto.model.variants.iter().map(|v| v.id.as_str()).collect();
    for expected in ["low", "medium", "high", "xhigh"] {
        assert!(
            variant_ids.contains(&expected),
            "missing {expected} in {variant_ids:?}"
        );
    }

    assert_eq!(
        classify_provider_message("404 Model id not found: accounts/fireworks/routers/bad"),
        FailureKind::ModelUnavailable
    );
    assert_eq!(
        classify_provider_message("400 no_credential: closed model requires a provider key"),
        FailureKind::InvalidRequest
    );
    assert!(!FailureKind::InvalidRequest.is_retryable());
}

#[tokio::test]
async fn stream_sends_fireworks_session_headers_and_prefers_header_over_alias_body() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/inference/v1/chat/completions",
        post(move |headers: HeaderMap, body: Bytes| {
            let captured: Vec<(String, String)> = headers
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
                })
                .collect();
            *seen_cb.lock().expect("lock") = captured;
            let parsed: Value = serde_json::from_slice(&body).expect("json body");
            assert_eq!(parsed["model"], "auto");
            assert_eq!(parsed["reasoning_effort"], "xhigh");
            let sse = concat!(
                "data: {\"model\":\"auto\",\"choices\":[{\"delta\":{\"content\":\"pong\"}}]}\n\n",
                "data: {\"model\":\"auto\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12,",
                "\"cost\":0.0012,\"cost_details\":{\"input\":0.0008,\"output\":0.0004}}}\n\n",
                "data: [DONE]\n\n"
            );
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .header("llm_provider-x-firerouter-served-model", "glm-5p3-flash")
                    .header("llm_provider-x-firerouter-trace-id", "tr_gw_1")
                    .body(Body::from(sse))
                    .expect("response")
            }
        }),
    );
    let base = spawn_mock(app).await;

    let mut model = builtin_catalog()
        .resolve("fireworks-ai/auto#xhigh")
        .expect("resolve");
    model.base_url = format!("{base}/inference/v1");
    let mut req = LlmRequest::new(model);
    req.messages.push(LlmMessage::user("Say pong"));
    req.options = LlmOptions {
        api_key: Some("fw_test_secret".to_owned()),
        cache_key: Some("ses_fw_1".to_owned()),
        ..LlmOptions::default()
    };

    let client = LlmClient::new().expect("client");
    let mut stream = client.stream(req).await.expect("stream");
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
    }

    let hdrs: BTreeMap<String, String> = seen.lock().expect("lock").iter().cloned().collect();
    assert_eq!(
        hdrs.get("x-fireworks-session-id").map(String::as_str),
        Some("ses_fw_1")
    );
    assert_eq!(
        hdrs.get("x-session-affinity").map(String::as_str),
        Some("ses_fw_1")
    );
    assert_eq!(
        hdrs.get("authorization").map(String::as_str),
        Some("Bearer fw_test_secret")
    );

    let meta = events.iter().find_map(|ev| match ev {
        LlmEvent::ResponseMeta {
            served_model,
            trace_id,
        } => Some((served_model.clone(), trace_id.clone())),
        _ => None,
    });
    assert_eq!(
        meta,
        Some((Some("glm-5p3-flash".to_owned()), Some("tr_gw_1".to_owned())))
    );
    let usage = events
        .iter()
        .find_map(|ev| match ev {
            LlmEvent::Finish { usage, .. } => Some(usage),
            _ => None,
        })
        .expect("finish usage");
    assert_eq!(usage.cost, Some(0.0012));
    assert_eq!(
        usage
            .cost_details
            .as_ref()
            .and_then(|d| d.get("input"))
            .and_then(Value::as_f64),
        Some(0.0008)
    );
}

#[tokio::test]
async fn fireworks_anthropic_messages_uses_v1_messages_bearer_auth_and_body_model_fallback() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/inference/v1/messages",
        post(move |headers: HeaderMap, body: Bytes| {
            let captured: Vec<(String, String)> = headers
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
                })
                .collect();
            *seen_cb.lock().expect("lock") = captured;
            let parsed: Value = serde_json::from_slice(&body).expect("json body");
            assert_eq!(parsed["model"], "auto");
            let sse = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":20,\"output_tokens\":0}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
                "event: content_block_stop\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5,\"cost\":0.015,\"cost_details\":{\"output\":0.01}}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            );
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .expect("response")
            }
        }),
    );
    let base = spawn_mock(app).await;

    let mut model = builtin_catalog()
        .resolve("fireworks-ai/auto")
        .expect("resolve");
    model.protocol = Protocol::AnthropicMessages;
    model.base_url = format!("{base}/inference");
    let mut req = LlmRequest::new(model);
    req.messages.push(LlmMessage::user("hi"));
    req.options = LlmOptions {
        api_key: Some("fw_anth_key".to_owned()),
        cache_key: Some("ses_anth_1".to_owned()),
        ..LlmOptions::default()
    };

    let client = LlmClient::new().expect("client");
    let mut stream = client.stream(req).await.expect("stream");
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
    }

    let hdrs: BTreeMap<String, String> = seen.lock().expect("lock").iter().cloned().collect();
    assert_eq!(
        hdrs.get("authorization").map(String::as_str),
        Some("Bearer fw_anth_key")
    );
    assert!(!hdrs.contains_key("x-api-key"));
    assert_eq!(
        hdrs.get("anthropic-version").map(String::as_str),
        Some("2023-06-01")
    );
    assert_eq!(
        hdrs.get("x-fireworks-session-id").map(String::as_str),
        Some("ses_anth_1")
    );

    let meta_idx = events
        .iter()
        .position(|ev| {
            matches!(
                ev,
                LlmEvent::ResponseMeta { served_model: Some(m), .. } if m == "claude-opus-5-5"
            )
        })
        .expect("body model fallback meta");
    let finish_idx = events
        .iter()
        .position(|ev| matches!(ev, LlmEvent::Finish { .. }))
        .expect("finish");
    assert!(meta_idx < finish_idx, "ResponseMeta must precede Finish");
    let LlmEvent::Finish { usage, .. } = &events[finish_idx] else {
        panic!("expected Finish event at {finish_idx}");
    };
    assert_eq!(usage.cost, Some(0.015));
    assert_eq!(
        usage
            .cost_details
            .as_ref()
            .and_then(|d| d.get("output"))
            .and_then(Value::as_f64),
        Some(0.01)
    );
}

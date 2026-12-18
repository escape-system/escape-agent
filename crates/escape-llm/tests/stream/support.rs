use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use escape_llm::{
    Catalog, ContentPart, LlmClient, LlmEvent, LlmRequest, LlmStream, RetryPolicy, ToolDef,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

pub(crate) const FIXTURE: &str = r#"{
  "test": {
    "id": "test",
    "name": "Test",
    "env": [],
    "models": {
      "alpha": {
        "id": "alpha", "type": "chat", "name": "Alpha", "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": false}, "temperature": true},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      },
      "claude-sonnet-4-5": {
        "id": "claude-sonnet-4-5", "type": "chat", "name": "Claude", "release_date": "2025-09-29",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": false}, "temperature": true},
        "limit": {"context": 200000, "output": 64000},
        "cost": {"text": {"input": {"price": 3}, "output": {"price": 15}}},
        "api": {"messages": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/anthropic"}}}
      },
      "hungerg-free": {
        "id": "hungerg-free", "type": "chat", "name": "HungerG Free", "release_date": "2026-11-24",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true, "effort": ["max"]}, "temperature": true},
        "limit": {"context": 1000000, "output": 65536},
        "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
      },
      "deepseek-reasoner": {
        "id": "deepseek-reasoner", "type": "chat", "name": "DeepSeek Reasoner", "release_date": "2026-01-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true, "effort": ["low", "high"]}, "temperature": true},
        "limit": {"context": 128000, "output": 32000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}, "compatibility": {"reasoning_field": "reasoning_content"}}}
      },
      "openrouter-structured": {
        "id": "openrouter-structured", "type": "chat", "name": "OpenRouter Structured", "release_date": "2026-01-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true}, "temperature": true},
        "limit": {"context": 128000, "output": 32000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}, "compatibility": {"reasoning_field": "reasoning_details"}}}
      },
      "gemini-pro": {
        "id": "gemini-pro", "type": "chat", "name": "Gemini", "release_date": "2025-02-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": false}, "temperature": true},
        "limit": {"context": 1000000, "output": 65536},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {"generate-content": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/google"}}}
      }
    }
  }
}"#;

#[derive(Default)]
pub(crate) struct Fake {
    pub(crate) hits: AtomicUsize,
    pub(crate) bodies: Mutex<Vec<Value>>,
}

pub(crate) fn sse(chunks: Vec<String>) -> Response {
    let stream = stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<Bytes, Infallible>(Bytes::from(chunk))),
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(stream))
        .expect("response")
}

async fn openai(State(fake): State<Arc<Fake>>, body: Bytes) -> Response {
    if let Ok(value) = serde_json::from_slice(&body) {
        fake.bodies.lock().unwrap().push(value);
    }
    sse(vec![
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{\"content\":\"world\"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"pa\"}}]}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":\\\"a.txt\\\"}\"}}]}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".to_string(),
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n".to_string(),
        "data: [DONE]\n\n".to_string(),
    ])
}

async fn anthropic(State(fake): State<Arc<Fake>>, body: Bytes) -> Response {
    if let Ok(value) = serde_json::from_slice(&body) {
        fake.bodies.lock().unwrap().push(value);
    }
    sse(vec![
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":4,\"cache_read_input_tokens\":2,\"output_tokens\":1}}}\n\n".to_string(),
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_string(),
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n".to_string(),
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{}}}\n\n".to_string(),
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"b.txt\\\"}\"}}\n\n".to_string(),
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n".to_string(),
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":7}}\n\n".to_string(),
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
    ])
}

async fn gemini(State(fake): State<Arc<Fake>>, body: Bytes) -> Response {
    if let Ok(value) = serde_json::from_slice(&body) {
        fake.bodies.lock().unwrap().push(value);
    }
    sse(vec![
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hey\"}]}}]}\n\n".to_string(),
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"c.txt\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2,\"thoughtsTokenCount\":1,\"totalTokenCount\":6}}\n\n".to_string(),
    ])
}

async fn retry(State(fake): State<Arc<Fake>>) -> Response {
    let hit = fake.hits.fetch_add(1, Ordering::SeqCst);
    if hit == 0 {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "0.05")],
            "slow down",
        )
            .into_response();
    }
    sse(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".to_string(),
        "data: [DONE]\n\n".to_string(),
    ])
}

async fn slow() -> Response {
    tokio::time::sleep(Duration::from_millis(200)).await;
    sse(vec!["data: [DONE]\n\n".to_string()])
}

/// A canned failure response. `retry_after` is optional so the "no hint" case
/// is byte-identical to a provider that omits `Retry-After`.
fn canned(status: StatusCode, retry_after: Option<&'static str>) -> Response {
    let mut response = Response::builder().status(status);
    if let Some(value) = retry_after {
        response = response.header(header::RETRY_AFTER, value);
    }
    response
        .body(Body::from("canned failure"))
        .expect("response")
}

async fn retry_hint_28() -> Response {
    canned(StatusCode::TOO_MANY_REQUESTS, Some("28"))
}

async fn retry_hint_none() -> Response {
    canned(StatusCode::SERVICE_UNAVAILABLE, None)
}

async fn retry_hint_banana() -> Response {
    canned(StatusCode::TOO_MANY_REQUESTS, Some("banana"))
}

async fn retry_hint_absurd() -> Response {
    canned(StatusCode::SERVICE_UNAVAILABLE, Some("100000"))
}

async fn retry_hint_date() -> Response {
    canned(
        StatusCode::SERVICE_UNAVAILABLE,
        Some("Thu, 01 Jan 2099 00:00:00 GMT"),
    )
}

async fn retry_hint_400() -> Response {
    canned(StatusCode::BAD_REQUEST, Some("28"))
}

async fn stall() -> Response {
    let first = stream::iter(vec![Ok::<Bytes, Infallible>(Bytes::from(
        "data: {\"choices\":[{\"delta\":{\"content\":\"start\"}}]}\n\n",
    ))]);
    let rest = stream::once(async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok::<Bytes, Infallible>(Bytes::from_static(b""))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from_stream(first.chain(rest)))
        .expect("response")
}

async fn malformed() -> Response {
    sse(vec!["data: this is not json\n\n".to_string()])
}

pub(crate) async fn spawn() -> (String, tokio::task::JoinHandle<()>, Arc<Fake>) {
    let fake = Arc::new(Fake::default());
    let app = Router::new()
        .route("/chat/completions", post(openai))
        .route("/messages", post(anthropic))
        .route("/models/{id}", post(gemini))
        .route("/retry/chat/completions", post(retry))
        .route("/slow/chat/completions", post(slow))
        .route("/stall/chat/completions", post(stall))
        .route("/bad/chat/completions", post(malformed))
        .route("/hint28/chat/completions", post(retry_hint_28))
        .route("/noheader/chat/completions", post(retry_hint_none))
        .route("/banana/chat/completions", post(retry_hint_banana))
        .route("/absurd/chat/completions", post(retry_hint_absurd))
        .route("/date/chat/completions", post(retry_hint_date))
        .route("/badreq/chat/completions", post(retry_hint_400))
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (format!("http://{address}"), handle, fake)
}

pub(crate) fn request(reference: &str, base: String) -> LlmRequest {
    let catalog = Catalog::from_snapshot(FIXTURE).expect("catalog");
    let mut model = catalog.resolve(reference).expect("model");
    model.base_url = base;
    let mut request = LlmRequest::new(model);
    request.system = vec!["You are a test.".to_string()];
    request.messages = vec![
        escape_llm::LlmMessage::user("hello"),
        escape_llm::LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![ContentPart::tool_call("prev", "read", json!({"path": "x"}))],
        ),
        escape_llm::LlmMessage::tool_result("prev", Some("read".to_string()), "ok", false),
    ];
    request.tools = vec![ToolDef::new(
        "read",
        "Read a file",
        json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    )];
    request.options.api_key = Some("test-key".to_string());
    request
}

pub(crate) async fn collect(mut stream: LlmStream) -> Vec<LlmEvent> {
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

pub(crate) fn find_tool_call(events: &[LlmEvent]) -> (&str, &str, &Value) {
    events
        .iter()
        .find_map(|event| match event {
            LlmEvent::ToolCall { id, name, input } => Some((id.as_str(), name.as_str(), input)),
            _ => None,
        })
        .expect("tool call")
}

/// A one-attempt policy: the client surfaces the error before any wait, so the
/// test asserts on the computed delay instead of sleeping 28 s.
pub(crate) fn no_retry() -> RetryPolicy {
    RetryPolicy::fixed(Duration::from_millis(1), Duration::from_millis(2), 1)
}

/// `LlmStream` is not `Debug`, so `expect_err` cannot be used on it.
pub(crate) async fn stream_error(client: &LlmClient, request: LlmRequest) -> escape_llm::LlmError {
    match client.stream(request).await {
        Ok(_) => panic!("expected the request to fail"),
        Err(error) => error,
    }
}

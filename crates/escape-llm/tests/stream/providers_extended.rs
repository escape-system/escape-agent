use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use escape_llm::{
    Catalog, ContentPart, LlmClient, LlmEvent, LlmRequest, RetryPolicy, Timeouts, ToolDef,
};
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::support::{no_retry, request, sse, stream_error};

#[tokio::test(flavor = "multi_thread")]
async fn gemini_prompt_feedback_block_emits_policy_blocked_provider_error() {
    let app = Router::new().route(
        "/models/{*rest}",
        post(|| async {
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from(
                    "data: {\"promptFeedback\":{\"blockReason\":\"PROHIBITED_CONTENT\",\"blockReasonMessage\":\"blocked\"}}\n\n",
                ))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let mut stream = client
        .stream(request("test/gemini-pro", format!("http://{addr}")))
        .await
        .expect("stream opens");
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
    }
    server.abort();
    assert!(events.iter().any(|ev| matches!(
        ev,
        LlmEvent::ProviderError { message }
            if message.contains("policy_blocked")
                && escape_llm::classify_provider_message(message) == escape_llm::FailureKind::PolicyBlocked
    )));
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, LlmEvent::Finish { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_retry_info_and_terminal_quota_failure_work_over_http() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_retry = Arc::clone(&attempts);
    let app = Router::new()
        .route(
            "/terminal/models/{*rest}",
            post(move || {
                let counter = Arc::clone(&attempts_retry);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        json!({
                            "error": {
                                "code": 429,
                                "details": [{
                                    "@type": "type.googleapis.com/google.rpc.QuotaFailure",
                                    "violations": [{ "quotaValue": "0", "description": "enforced_spend_limit_reached" }]
                                }]
                            }
                        })
                        .to_string(),
                    )
                }
            }),
        )
        .route(
            "/hint/models/{*rest}",
            post(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    json!({
                        "error": {
                            "code": 429,
                            "details": [{
                                "@type": "type.googleapis.com/google.rpc.RetryInfo",
                                "retryDelay": "49s"
                            }]
                        }
                    })
                    .to_string(),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::fixed(
            Duration::from_millis(1),
            Duration::from_millis(2),
            5,
        ));
    let err = stream_error(
        &client,
        request("test/gemini-pro", format!("http://{addr}/terminal")),
    )
    .await;
    assert!(
        !err.is_retryable(),
        "terminal QuotaFailure must not retry: {err}"
    );
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "must abort immediately after 1 attempt"
    );

    let no_retry_client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let hint_err = stream_error(
        &no_retry_client,
        request("test/gemini-pro", format!("http://{addr}/hint")),
    )
    .await;
    assert_eq!(hint_err.retry_after_ms(), Some(49_000));
    server.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_interactions_uses_store_false_and_applies_variant_timeouts() {
    let seen = Arc::new(Mutex::new(Vec::<(Value, String)>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/interactions",
        post({
            let seen_cb = Arc::clone(&seen_cb);
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                let key = headers
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                seen_cb.lock().unwrap().push((body, key));
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(
                        "data: {\"event_type\":\"content.delta\",\"delta\":{\"type\":\"text\",\"text\":\"managed ok\"}}\n\n\
                         data: {\"event_type\":\"interaction.completed\",\"finish_reason\":\"completed\",\"usage\":{\"total_input_tokens\":100,\"total_cached_tokens\":25,\"total_output_tokens\":40,\"total_thought_tokens\":15,\"total_tokens\":140}}\n\n",
                    ))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut catalog = Catalog::embedded().unwrap().clone();
    escape_llm::catalog::refresh::apply_builtin_providers(&mut catalog);
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());

    let mut inter_model = catalog
        .resolve("google/antigravity-preview-09-2026")
        .unwrap();
    inter_model.base_url = format!("http://{addr}");
    let mut inter_req = LlmRequest::new(inter_model);
    inter_req.messages = vec![escape_llm::LlmMessage::user("hi")];
    inter_req.options.api_key = Some("AIza-test".to_owned());
    let mut inter_stream = client.stream(inter_req).await.unwrap();
    let mut collected = String::new();
    let mut finish_usage = None;
    while let Some(ev) = inter_stream.next().await {
        match ev {
            LlmEvent::TextDelta { delta } => collected.push_str(&delta),
            LlmEvent::Finish { usage, .. } => finish_usage = Some(usage),
            _ => {}
        }
    }
    assert_eq!(collected, "managed ok");
    let usage = finish_usage.expect("finish usage present");
    assert_eq!(usage.input_tokens, Some(100));
    assert_eq!(usage.cache_read_input_tokens, Some(25));
    assert_eq!(usage.non_cached_input_tokens, Some(75));
    assert_eq!(usage.output_tokens, Some(40));
    assert_eq!(usage.reasoning_tokens, Some(15));
    assert_eq!(usage.total_tokens, Some(140));
    assert_eq!(
        Timeouts::for_variant(Some("max"), None).header,
        Duration::from_secs(600)
    );
    assert_eq!(
        Timeouts::for_variant(Some("high"), None).header,
        Duration::from_secs(420)
    );
    assert_eq!(
        Timeouts::for_variant(Some("low"), None).header,
        Duration::from_secs(120)
    );

    server.abort();
    let guard = seen.lock().unwrap();
    assert_eq!(guard[0].0["store"], json!(false));
    assert_eq!(guard[0].1, "AIza-test");
}

#[tokio::test(flavor = "multi_thread")]
async fn vertex_anthropic_stream_raw_predict_and_modality_guard() {
    let seen = Arc::new(Mutex::new(Vec::<(Value, String)>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/publishers/anthropic/models/{path}",
        post({
            let seen_cb = Arc::clone(&seen_cb);
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                seen_cb.lock().unwrap().push((body, auth));
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(
                        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\n\
                         event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                         event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"vertex claude ok\"}}\n\n\
                         event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
                    ))
                    .unwrap()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let mut catalog = Catalog::embedded().unwrap().clone();
    escape_llm::catalog::refresh::apply_builtin_providers(&mut catalog);
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());

    let mut vertex_model = catalog
        .resolve("google-vertex/claude-opus-5-5@default")
        .unwrap();
    vertex_model.base_url = format!("http://{addr}/publishers/anthropic/models");
    let mut vertex_req = LlmRequest::new(vertex_model);
    vertex_req.messages = vec![escape_llm::LlmMessage::user("hi")];
    vertex_req.options.api_key = Some("ya29.test_adc_token".to_owned());
    let mut v_stream = client.stream(vertex_req.clone()).await.unwrap();
    let mut v_collected = String::new();
    while let Some(ev) = v_stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            v_collected.push_str(&delta);
        }
    }
    assert_eq!(v_collected, "vertex claude ok");

    vertex_req.messages = vec![escape_llm::LlmMessage::new(
        escape_llm::Role::User,
        vec![ContentPart::document(
            "audio/mp3",
            "AAA",
            Some("clip.mp3".to_owned()),
        )],
    )];
    let modality_err = stream_error(&client, vertex_req).await;
    assert!(
        modality_err.to_string().contains("input modalities"),
        "{modality_err}"
    );

    server.abort();
    let guard = seen.lock().unwrap();
    assert_eq!(guard[0].0["anthropic_version"], json!("vertex-2023-10-16"));
    assert!(
        guard[0].0.get("model").is_none(),
        "Vertex Anthropic omits redundant model body key"
    );
    assert_eq!(guard[0].1, "Bearer ya29.test_adc_token");
}

const RESPONSES_SNAPSHOT_FIXTURE: &str = r#"{
  "opencode-go": {
    "id": "opencode-go",
    "name": "OpenCode Go",
    "env": [],
    "models": {
      "subq-savant-1.4-free": {
        "id": "subq-savant-1.4-free",
        "type": "chat",
        "name": "SubQ Savant 1.4 Free",
        "release_date": "2026-12-06",
        "modalities": {"input": ["text", "image/png", "application/pdf"], "output": ["text"]},
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "effort": ["low", "high", "max"]},
          "temperature": false
        },
        "limit": {"context": 4194304, "output": 4194304},
        "api": {
          "responses": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/openai", "opencodeai": "@opencode/ai/providers/openai-compatible/responses"}
          }
        },
        "recommended_api": "responses"
      }
    }
  }
}"#;

#[tokio::test(flavor = "multi_thread")]
async fn openai_responses_tool_loop_sends_string_output_and_reasoning_max() {
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/responses",
        post({
            let seen_cb = Arc::clone(&seen_cb);
            move |axum::Json(body): axum::Json<Value>| async move {
                seen_cb.lock().unwrap().push(body);
                sse(vec![
                    "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"summary_index\":0,\"delta\":\"Thinking deeply\"}\n\n".to_owned(),
                    "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[]}}\n\n".to_owned(),
                    "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":0,\"delta\":\"Done\"}\n\n".to_owned(),
                    "event: response.output_text.done\ndata: {\"type\":\"response.output_text.done\",\"item_id\":\"msg_1\",\"output_index\":0,\"text\":\"Done\"}\n\n".to_owned(),
                    "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Done\"}]}}\n\n".to_owned(),
                    "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_42\",\"name\":\"read\",\"arguments\":\"\"}}\n\n".to_owned(),
                    "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":1,\"delta\":\"{\\\"path\\\":\\\"src/lib.rs\\\"}\"}\n\n".to_owned(),
                    "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc_1\",\"output_index\":1,\"arguments\":\"{\\\"path\\\":\\\"src/lib.rs\\\"}\"}\n\n".to_owned(),
                    "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"usage\":{\"input_tokens\":20,\"output_tokens\":8,\"input_tokens_details\":{\"cached_tokens\":5},\"output_tokens_details\":{\"reasoning_tokens\":3}}}}\n\n".to_owned(),
                ])
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let catalog = Catalog::from_snapshot(RESPONSES_SNAPSHOT_FIXTURE).unwrap();
    let mut model = catalog
        .resolve("opencode-go/subq-savant-1.4-free#max")
        .unwrap();
    model.base_url = format!("http://{addr}");

    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let mut request = LlmRequest::new(model);
    request.system = vec!["Be concise.".to_owned()];
    request.messages = vec![
        escape_llm::LlmMessage::user("Inspect the file"),
        escape_llm::LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![ContentPart::tool_call(
                "call_1",
                "read",
                json!({"path": "a.rs"}),
            )],
        ),
        escape_llm::LlmMessage::tool_result("call_1", Some("read".to_owned()), "", false),
    ];
    request.tools = vec![ToolDef {
        name: "read".to_owned(),
        description: "Read a file".to_owned(),
        input_schema: json!({"type": "object"}),
    }];
    request.options.api_key = Some("sk-test".to_owned());
    request.options.temperature = Some(0.5);

    let mut events = Vec::new();
    let mut stream = client.stream(request).await.unwrap();
    while let Some(ev) = stream.next().await {
        events.push(ev);
    }

    server.abort();
    let text_ends: Vec<&str> = events
        .iter()
        .filter_map(|ev| match ev {
            LlmEvent::TextEnd { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text_ends, vec!["Done"]);
    assert!(
        events.iter().any(
            |ev| matches!(ev, LlmEvent::ReasoningDelta { delta } if delta == "Thinking deeply")
        )
    );
    assert!(events.iter().any(|ev| matches!(ev, LlmEvent::ToolCall { id, name, input } if id == "call_42" && name == "read" && input["path"] == "src/lib.rs")));
    assert!(events.iter().any(|ev| matches!(ev, LlmEvent::Finish { reason, usage } if reason == "tool-calls" && usage.reasoning_tokens == Some(3))));

    let body = &seen.lock().unwrap()[0];
    assert_eq!(body["model"], "subq-savant-1.4-free");
    assert_eq!(body["store"], false);
    assert!(
        body.get("temperature").is_none(),
        "temperature must be omitted when unsupported"
    );
    assert_eq!(
        body["reasoning"],
        json!({"effort": "max", "summary": "auto"})
    );
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[3]["type"], "function_call_output");
    assert!(
        input[3]["output"].is_string(),
        "function_call_output.output must be string: {:?}",
        input[3]
    );
    assert_eq!(input[3]["output"], "");
}

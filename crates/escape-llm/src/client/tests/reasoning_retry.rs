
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
        id: crate::catalog::SharedStr::intern("none"),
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

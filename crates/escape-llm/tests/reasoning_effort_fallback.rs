//! Offline tests for automatic `max`/`xhigh` -> `high` reasoning-effort
//! downgrade on HTTP 400/422 rejections (including OpenDesign-compatible endpoints).

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::post;
use escape_llm::registry::{CatalogPipeline, builtin_registry};
use escape_llm::{Catalog, LlmClient, LlmEvent, LlmMessage, LlmOptions, LlmRequest, RetryPolicy};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

async fn spawn_effort_server(reject_non_effort: bool) -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: Bytes| {
            let seen_inner = Arc::clone(&seen_clone);
            async move {
                let parsed: Value = serde_json::from_slice(&body).expect("json");
                seen_inner.lock().expect("lock").push(parsed.clone());
                if reject_non_effort {
                    return Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({"error":{"message":"invalid model id"}}).to_string(),
                        ))
                        .expect("resp");
                }
                if parsed["reasoning_effort"] == "max" || parsed["reasoning_effort"] == "xhigh" {
                    return Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            json!({
                                "error": {
                                    "message": "Invalid reasoning_effort 'max'; allowed values: low, medium, high"
                                }
                            })
                            .to_string(),
                        ))
                        .expect("resp");
                }
                let sse = "data: {\"id\":\"1\",\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .expect("resp")
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), seen)
}

fn opendesign_max_model(base_url: &str) -> escape_llm::ResolvedModel {
    let catalog = CatalogPipeline::new(builtin_registry())
        .with_base(Catalog::default())
        .with_builtins(true)
        .build()
        .expect("catalog");
    let mut model = catalog
        .resolve("opendesign/deepseek-v4.1-flash-1214#high")
        .expect("resolve opendesign model");
    base_url.clone_into(&mut model.base_url);
    let mut settings = serde_json::Map::new();
    settings.insert("reasoningEffort".to_owned(), json!("max"));
    model.variant = Some(escape_llm::Variant {
        id: escape_llm::SharedStr::intern("max"),
        settings: Some(Arc::new(settings)),
        headers: None,
        body: None,
    });
    model
}

#[test]
fn opendesign_builtin_exposes_low_medium_high_and_max() {
    let catalog = CatalogPipeline::new(builtin_registry())
        .with_base(Catalog::default())
        .with_builtins(true)
        .build()
        .expect("catalog");
    let model = catalog
        .model("opendesign", "deepseek-v4.1-flash-1214")
        .expect("opendesign starter model");
    let ids: Vec<&str> = model.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, vec!["low", "medium", "high", "max"]);
}

#[tokio::test]
async fn max_reasoning_effort_rejection_falls_back_once_to_high() {
    let (base_url, seen) = spawn_effort_server(false).await;
    let model = opendesign_max_model(&base_url);
    let client = LlmClient::new()
        .expect("client")
        .with_retry_policy(RetryPolicy::single_attempt());

    let mut stream = client
        .stream(LlmRequest {
            model,
            system: Vec::new(),
            messages: vec![LlmMessage::user("ping")],
            tools: Vec::new(),
            options: LlmOptions {
                api_key: Some("od_test_key".to_owned()),
                ..LlmOptions::default()
            },
        })
        .await
        .expect("fallback succeeds with high");

    let mut text = String::new();
    while let Some(event) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = event {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "ok");
    let requests = seen.lock().expect("lock");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["reasoning_effort"], "max");
    assert_eq!(requests[1]["reasoning_effort"], "high");
}

#[tokio::test]
async fn unrelated_400_error_does_not_trigger_effort_fallback() {
    let (base_url, seen) = spawn_effort_server(true).await;
    let model = opendesign_max_model(&base_url);
    let client = LlmClient::new()
        .expect("client")
        .with_retry_policy(RetryPolicy::single_attempt());

    let err = client
        .stream(LlmRequest {
            model,
            system: Vec::new(),
            messages: vec![LlmMessage::user("ping")],
            tools: Vec::new(),
            options: LlmOptions {
                api_key: Some("od_test_key".to_owned()),
                ..LlmOptions::default()
            },
        })
        .await
        .err()
        .expect("unrelated 400 fails immediately");
    assert!(err.to_string().contains("invalid model id"), "{err}");
    assert_eq!(seen.lock().expect("lock").len(), 1);
}

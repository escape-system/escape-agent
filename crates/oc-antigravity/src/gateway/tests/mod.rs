mod inband;

use super::*;
use crate::AntigravityTokenExchange;
use crate::config::AntigravityConfig;
use crate::constants::AntigravityEndpoints;
use crate::service::{AntigravityService, now_ms};
use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use futures_util::StreamExt;
use oc_llm::{Catalog, LlmClient, LlmEvent, LlmMessage, LlmRequest, LlmTransportHook};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;

#[test]
fn empty_retry_backoff_and_pool_counters_are_independent() {
    let cfg = AntigravityConfig {
        empty_response_max_attempts: 2,
        empty_response_retry_delay_ms: 1000,
        empty_response_max_delay_ms: 20_000,
        ..AntigravityConfig::default()
    };
    // Two header styles/pools each get their own attempt counter.
    let mut counters = [0u32, 0u32];
    assert_eq!(
        record_empty_attempt(&cfg, &mut counters[0]),
        EmptyRetry::Backoff { backoff_ms: 1000 }
    );
    assert_eq!(
        record_empty_attempt(&cfg, &mut counters[1]),
        EmptyRetry::Backoff { backoff_ms: 1000 }
    );
    // Exhausting the primary pool does not consume the fallback's budget.
    assert_eq!(
        record_empty_attempt(&cfg, &mut counters[0]),
        EmptyRetry::Exhausted { attempts: 2 }
    );
    assert_eq!(
        record_empty_attempt(&cfg, &mut counters[1]),
        EmptyRetry::Exhausted { attempts: 2 }
    );

    // Default config produces an exponential (not fixed) delay sequence.
    let defaults = AntigravityConfig::default();
    let delays: Vec<u64> = (0..4)
        .map(|n| defaults.empty_response_backoff_ms(n))
        .collect();
    assert_eq!(delays, vec![2000, 4000, 8000, 16_000]);
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_streams_and_fails_over_on_429() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1internal:streamGenerateContent",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        return Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .body(axum::body::Body::from(
                                r#"{"error":{"message":"RATE_LIMIT_EXCEEDED","details":[{"retryDelay":"5s"}]}}"#,
                            ))
                            .expect("resp");
                    }
                    let sse = concat!(
                        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Antigravity OK\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(sse))
                        .expect("sse")
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let endpoints = AntigravityEndpoints::mock(&format!("http://127.0.0.1:{port}"));
    let svc = AntigravityService::in_memory_for_test(None, AntigravityConfig::default(), endpoints)
        .await
        .expect("svc");

    let future_exp = now_ms() + 3_600_000;
    for (idx, email) in ["one@ex.com", "two@ex.com"].into_iter().enumerate() {
        svc.upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: format!("1//tok_{idx}|proj_{idx}"),
                refresh_token: format!("1//tok_{idx}"),
                access: format!("ya29.tok_{idx}"),
                expires: future_exp,
                email: Some(email.to_owned()),
                project_id: format!("proj_{idx}"),
                explicit_project_id: Some(format!("proj_{idx}")),
                managed_project_id: None,
            },
            None,
        )
        .await
        .expect("add account");
    }

    let mut catalog = Catalog::from_snapshot("{}").expect("empty");
    svc.overlay_catalog(&mut catalog);
    let resolved = catalog
        .resolve("google/antigravity-gemini-3.1-pro#low")
        .expect("resolve");

    let client = LlmClient::new().expect("client");
    client.set_hook(Some(Arc::new(svc)));

    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("hi")];
    let mut stream = client.stream(req).await.expect("stream");
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "Antigravity OK");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn shared_client_hook_resolves_gemini4_and_dynamic_models() {
    let svc = AntigravityService::in_memory_for_test(
        None,
        AntigravityConfig::default(),
        crate::AntigravityEndpoints::default(),
    )
    .await
    .expect("svc");

    let client = oc_llm::SharedLlmClient::new(LlmClient::new().expect("client"));
    let hook: Arc<dyn LlmTransportHook> = Arc::new(svc);
    client.set_hook(Some(hook));

    let empty = Catalog::from_snapshot("{}").expect("empty");
    let hydrogen = client
        .resolve_model(&empty, "google/antigravity-gemini-4-hydrogen#xhigh")
        .expect("hydrogen resolves via hook");
    assert_eq!(hydrogen.model.id, "antigravity-gemini-4-hydrogen");
    assert_eq!(
        hydrogen.variant.as_ref().map(|v| v.id.as_str()),
        Some("xhigh")
    );
    assert!(
        client
            .dynamic_models()
            .iter()
            .any(|m| m.id == "antigravity-gemini-4-hydrogen")
    );
}

/// Serve `app` on an ephemeral port and point mock endpoints at it.
pub(super) async fn mock_endpoints(app: Router) -> AntigravityEndpoints {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    AntigravityEndpoints::mock(&format!("http://127.0.0.1:{port}"))
}

/// Seed the two accounts both in-band tests rotate between.
pub(super) async fn add_two_accounts(svc: &AntigravityService) {
    let future_exp = now_ms() + 3_600_000;
    for (idx, email) in ["one@ex.com", "two@ex.com"].into_iter().enumerate() {
        svc.upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: format!("1//tok_{idx}|proj_{idx}"),
                refresh_token: format!("1//tok_{idx}"),
                access: format!("ya29.tok_{idx}"),
                expires: future_exp,
                email: Some(email.to_owned()),
                project_id: format!("proj_{idx}"),
                explicit_project_id: Some(format!("proj_{idx}")),
                managed_project_id: None,
            },
            None,
        )
        .await
        .expect("add account");
    }
}

/// Resolve the shared test model against a catalog overlaid by `svc`.
pub(super) fn resolve_pro(svc: &AntigravityService) -> oc_llm::ResolvedModel {
    let mut catalog = Catalog::from_snapshot("{}").expect("empty");
    svc.overlay_catalog(&mut catalog);
    catalog
        .resolve("google/antigravity-gemini-3.1-pro#low")
        .expect("resolve")
}

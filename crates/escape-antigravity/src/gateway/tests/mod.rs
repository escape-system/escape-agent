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
use escape_llm::{Catalog, LlmClient, LlmEvent, LlmMessage, LlmRequest, LlmTransportHook};
use futures_util::StreamExt;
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

    let client = escape_llm::SharedLlmClient::new(LlmClient::new().expect("client"));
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
pub(super) fn resolve_pro(svc: &AntigravityService) -> escape_llm::ResolvedModel {
    let mut catalog = Catalog::from_snapshot("{}").expect("empty");
    svc.overlay_catalog(&mut catalog);
    catalog
        .resolve("google/antigravity-gemini-3.1-pro#low")
        .expect("resolve")
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_401_propagates_secondary_429_and_midstream_quota_cools_account() {
    let stream_calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/token",
            post(|| async {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({
                        "access_token": "ya29.refreshed",
                        "expires_in": 3600
                    })),
                )
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            post({
                let stream_calls = stream_calls.clone();
                move || {
                    let stream_calls = stream_calls.clone();
                    async move {
                        match stream_calls.fetch_add(1, Ordering::SeqCst) {
                            0 => Response::builder()
                                .status(StatusCode::UNAUTHORIZED)
                                .body(axum::body::Body::from("invalid token"))
                                .expect("401"),
                            1 => Response::builder()
                                .status(StatusCode::TOO_MANY_REQUESTS)
                                .body(axum::body::Body::from(
                                    r#"{"error":{"message":"QUOTA_EXHAUSTED","details":[{"retryDelay":"45s"}]}}"#,
                                ))
                                .expect("429"),
                            _ => {
                                let sse = concat!(
                                    "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Failover OK\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
                                    "data: [DONE]\n\n"
                                );
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "text/event-stream")
                                    .body(axum::body::Body::from(sse))
                                    .expect("sse")
                            }
                        }
                    }
                }
            }),
        );

    let endpoints = mock_endpoints(app).await;
    let svc = AntigravityService::in_memory_for_test(None, AntigravityConfig::default(), endpoints)
        .await
        .expect("svc");
    add_two_accounts(&svc).await;
    let resolved = resolve_pro(&svc);

    // 401 -> token refresh -> 429 on account 0 must cool account 0 (not mask as 401) and fail over to account 1.
    let client = LlmClient::new().expect("client");
    client.set_hook(Some(Arc::new(svc.clone())));
    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("hi")];
    let mut stream = client.stream(req).await.expect("stream");
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "Failover OK");
    let statuses = svc.list_accounts_status().expect("list status");
    assert!(
        statuses.iter().any(|a| !a.rate_limits.is_empty()),
        "401 retry receiving 429 must record rate limit cooldown on the retried account: {statuses:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn midstream_quota_exhausted_cools_serving_account() {
    let midstream_app = Router::new().route(
        "/v1internal:streamGenerateContent",
        post(|| async {
            let chunk_stream = futures_util::stream::unfold(0_u8, |step| async move {
                match step {
                    0 => Some((
                        Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from_static(
                            b"data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial \"}]}}]}}\n\n",
                        )),
                        1,
                    )),
                    1 => {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        Some((
                            Ok(bytes::Bytes::from_static(
                                b"data: {\"response\":{\"error\":{\"message\":\"RESOURCE_EXHAUSTED: Quota exceeded\"}}}\n\n",
                            )),
                            2,
                        ))
                    }
                    _ => None,
                }
            });
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(chunk_stream))
                .expect("sse")
        }),
    );
    let mid_endpoints = mock_endpoints(midstream_app).await;
    let svc2 =
        AntigravityService::in_memory_for_test(None, AntigravityConfig::default(), mid_endpoints)
            .await
            .expect("svc2");
    add_two_accounts(&svc2).await;
    let client2 = LlmClient::new().expect("client2");
    client2.set_hook(Some(Arc::new(svc2.clone())));
    let mut req2 = LlmRequest::new(resolve_pro(&svc2));
    req2.messages = vec![LlmMessage::user("hi")];
    let mut stream2 = client2.stream(req2).await.expect("stream2");
    let mut saw_midstream_err = false;
    while let Some(ev) = stream2.next().await {
        if let LlmEvent::ProviderError { .. } = ev {
            saw_midstream_err = true;
        }
    }
    assert!(saw_midstream_err);
    let statuses2 = svc2.list_accounts_status().expect("list status 2");
    assert!(
        statuses2.iter().any(|a| !a.rate_limits.is_empty()),
        "mid-stream QuotaExhausted must cool down the serving account: {statuses2:?}"
    );
}

use super::{add_two_accounts, mock_endpoints, resolve_pro};
use crate::AntigravityTokenExchange;
use crate::config::AntigravityConfig;
use crate::service::{AntigravityService, now_ms};
use axum::Router;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use escape_llm::{Catalog, LlmClient, LlmEvent, LlmMessage, LlmRequest};
use futures_util::StreamExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// An in-band SSE error frame on an HTTP 200 stream must attribute the failure to the
/// serving account and rotate to the next one instead of killing the turn.
#[tokio::test(flavor = "multi_thread")]
async fn gateway_rotates_on_in_band_quota_error() {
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
                        // HTTP 200 carrying an in-band quota frame, then EOF.
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(
                                "data: {\"error\":{\"message\":\"Resource has been exhausted (e.g. check quota).\"}}\n\n",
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

    let endpoints = mock_endpoints(app).await;
    let svc = AntigravityService::in_memory_for_test(None, AntigravityConfig::default(), endpoints)
        .await
        .expect("svc");
    add_two_accounts(&svc).await;

    let resolved = resolve_pro(&svc);

    let client = LlmClient::new().expect("client");
    client.set_hook(Some(Arc::new(svc.clone())));

    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("hi")];
    let mut stream = client
        .stream(req)
        .await
        .expect("stream rotates to account 2");
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            text.push_str(&delta);
        }
    }

    assert_eq!(text, "Antigravity OK");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "second account must be tried"
    );

    let status = svc.list_accounts_status().expect("status");
    // `select_for_request` starts at the Gemini sticky cursor, so the account the mock
    // exhausted is not necessarily index 0: identify it by its cooldown, not by position.
    let cooling: Vec<&_> = status
        .iter()
        .filter(|acct| !acct.rate_limits.is_empty())
        .collect();
    assert_eq!(
        cooling.len(),
        1,
        "exactly one account must carry the in-band cooldown, got {status:#?}"
    );
    assert!(
        cooling[0]
            .rate_limits
            .keys()
            .any(|k| k.starts_with("gemini-antigravity")),
        "cooldown must be recorded under the Gemini family key: {:?}",
        cooling[0].rate_limits
    );

    let served: Vec<&_> = status
        .iter()
        .filter(|acct| acct.rate_limits.is_empty())
        .collect();
    assert_eq!(served.len(), 1, "one account must be left untouched");
    assert!(
        served[0].last_used > 0,
        "the untouched account must be the one that served the request"
    );
}

/// When every account is exhausted in-band the surfaced error must be a pool-level
/// cooling-down message naming a reset time, never the raw provider sentence.
#[tokio::test(flavor = "multi_thread")]
async fn all_accounts_cooling_down_is_reported() {
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1internal:streamGenerateContent",
        post({
            let hits = hits.clone();
            move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(
                            "data: {\"error\":{\"message\":\"Resource has been exhausted (e.g. check quota).\"}}\n\n",
                        ))
                        .expect("resp")
                }
            }
        }),
    );

    let endpoints = mock_endpoints(app).await;
    let cfg = AntigravityConfig {
        // No per-turn wait budget: the pool must report instead of sleeping.
        max_rate_limit_wait_seconds: 0,
        ..AntigravityConfig::default()
    };
    let svc = AntigravityService::in_memory_for_test(None, cfg, endpoints)
        .await
        .expect("svc");
    add_two_accounts(&svc).await;

    let resolved = resolve_pro(&svc);

    let client = LlmClient::new().expect("client");
    client.set_hook(Some(Arc::new(svc)));

    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("hi")];
    let err = client
        .stream(req)
        .await
        .err()
        .expect("both accounts exhausted must error");
    let message = err.to_string();

    assert!(
        message.contains("cooling down"),
        "expected a cooling-down message, got: {message}"
    );
    assert!(
        message.contains("until"),
        "expected a reset time in the message, got: {message}"
    );
    assert!(
        !message.contains("Resource has been exhausted"),
        "raw provider text must not surface: {message}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2, "each account tried once");
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_rotates_on_empty_response_and_forwards_cache_key_as_session_id() {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen_sessions = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let app = Router::new().route(
        "/v1internal:streamGenerateContent",
        post({
            let hits = hits.clone();
            let seen_sessions = seen_sessions.clone();
            move |body: axum::body::Bytes| {
                let hits = hits.clone();
                let seen_sessions = seen_sessions.clone();
                async move {
                    let sid = serde_json::from_slice::<serde_json::Value>(&body)
                        .ok()
                        .and_then(|v| {
                            v.pointer("/request/sessionId")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        });
                    seen_sessions.lock().expect("lock").push(sid);
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(
                                "data: {\"response\":{\"candidates\":[]}}\n\ndata: [DONE]\n\n",
                            ))
                            .expect("resp");
                    }
                    let sse = concat!(
                        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Second OK\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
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

    let endpoints = mock_endpoints(app).await;
    let cfg = AntigravityConfig {
        empty_response_retry_delay_ms: 10,
        empty_response_max_delay_ms: 10,
        ..AntigravityConfig::default()
    };
    let svc = AntigravityService::in_memory_for_test(None, cfg, endpoints)
        .await
        .expect("svc");
    add_two_accounts(&svc).await;
    let resolved = resolve_pro(&svc);

    let client = LlmClient::new().expect("client");
    client.set_hook(Some(Arc::new(svc)));

    let mut req = LlmRequest::new(resolved);
    req.options.cache_key = Some("ses_real_session_123".to_owned());
    req.messages = vec![LlmMessage::user("hi")];
    let mut stream = client
        .stream(req)
        .await
        .expect("second account succeeds without exhausting");
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            text.push_str(&delta);
        }
    }

    assert_eq!(text, "Second OK");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let sessions = seen_sessions.lock().expect("lock");
    assert_eq!(
        sessions.as_slice(),
        &[
            Some("ses_real_session_123".to_owned()),
            Some("ses_real_session_123".to_owned())
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gateway_advances_to_fallback_pool_when_primary_exhausts_empty_responses() {
    let user_agents = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let app = Router::new().route(
        "/v1internal:streamGenerateContent",
        post({
            let user_agents = user_agents.clone();
            move |headers: axum::http::HeaderMap| {
                let user_agents = user_agents.clone();
                async move {
                    let ua = headers
                        .get("user-agent")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    let is_antigravity = ua.contains("antigravity");
                    user_agents.lock().expect("lock").push(ua);
                    if is_antigravity {
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from(
                                "data: {\"response\":{\"candidates\":[]}}\n\ndata: [DONE]\n\n",
                            ))
                            .expect("empty resp");
                    }
                    let sse = concat!(
                        "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"GeminiCli fallback OK\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(sse))
                        .expect("fallback sse")
                }
            }
        }),
    );

    let endpoints = mock_endpoints(app).await;
    let cfg = AntigravityConfig {
        cli_first: false,
        quota_fallback: true,
        empty_response_max_attempts: 2,
        empty_response_retry_delay_ms: 5,
        empty_response_max_delay_ms: 5,
        ..AntigravityConfig::default()
    };
    let svc = AntigravityService::in_memory_for_test(None, cfg, endpoints)
        .await
        .expect("svc");
    let future_exp = now_ms() + 3_600_000;
    svc.upsert_exchange_result(
        AntigravityTokenExchange {
            refresh: "1//tok_single|proj_single".to_owned(),
            refresh_token: "1//tok_single".to_owned(),
            access: "ya29.tok_single".to_owned(),
            expires: future_exp,
            email: Some("single@ex.com".to_owned()),
            project_id: "proj_single".to_owned(),
            explicit_project_id: Some("proj_single".to_owned()),
            managed_project_id: None,
        },
        None,
    )
    .await
    .expect("add single account");

    let mut catalog = Catalog::from_snapshot("{}").expect("empty");
    svc.overlay_catalog(&mut catalog);
    let hydrogen = catalog
        .resolve("google/antigravity-gemini-4-hydrogen#high")
        .expect("resolve hydrogen");

    let client = LlmClient::new().expect("client");
    client.set_hook(Some(Arc::new(svc)));

    let mut req = LlmRequest::new(hydrogen);
    req.messages = vec![LlmMessage::user("hi")];
    let mut stream = client
        .stream(req)
        .await
        .expect("gemini-cli fallback pool succeeds after antigravity pool empty exhaustion");
    let mut text = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "GeminiCli fallback OK");
    let uas = user_agents.lock().expect("lock");
    assert!(uas.iter().any(|u| u.contains("antigravity")));
    assert!(uas.iter().any(|u| !u.contains("antigravity")));
}

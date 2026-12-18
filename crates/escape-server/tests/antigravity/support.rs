use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use escape_antigravity::{
    AntigravityConfig, AntigravityEndpoints, AntigravityService, AntigravityTokenExchange,
};
use escape_config::{ConfigService, LoadOptions};
use escape_server::{AppState, catalog_from_config};
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

pub(crate) struct MockCloudUpstream {
    base_url: String,
    pub(crate) stream_hits: Arc<AtomicUsize>,
}

fn mock_auth_routes() -> Router {
    Router::new()
        .route(
            "/token",
            post(|| async {
                axum::Json(json!({
                    "access_token": "[REDACTED_SECRET]",
                    "expires_in": 3600,
                    "refresh_token": "1//mock_refresh_1",
                    "token_type": "Bearer"
                }))
            }),
        )
        .route(
            "/userinfo",
            get(|| async {
                axum::Json(json!({
                    "email": "tester@example.com",
                    "verified_email": true
                }))
            }),
        )
        .route(
            "/v1internal:loadCodeAssist",
            post(|| async {
                axum::Json(json!({
                    "cloudaicompanionProject": { "id": "mock-proj-123" },
                    "currentTier": { "id": "standard-tier", "name": "Standard" }
                }))
            }),
        )
}

fn mock_catalog_routes() -> Router {
    Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            post(|| async {
                axum::Json(json!({
                    "models": {
                        "gemini-3.5-pro-ultra": {
                            "displayName": "Gemini 3.5 Pro Ultra",
                            "supportsThinking": true,
                            "maxTokens": 1_048_576,
                            "maxOutputTokens": 65_536,
                            "quotaInfo": {
                                "remainingFraction": 0.9,
                                "resetTime": "2030-01-01T00:00:00Z"
                            }
                        },
                        "claude-sonnet-4-6": {
                            "displayName": "Claude Sonnet 4.6",
                            "supportsThinking": true,
                            "quotaInfo": {
                                "remainingFraction": 0.85,
                                "resetTime": "2030-01-01T00:00:00Z"
                            }
                        }
                    }
                }))
            }),
        )
        .route(
            "/v1internal:retrieveUserQuota",
            post(|| async {
                axum::Json(json!({
                    "buckets": [
                        {
                            "modelId": "gemini-2.5-pro",
                            "remainingFraction": 0.75,
                            "resetTime": "2030-01-01T00:00:00Z"
                        }
                    ]
                }))
            }),
        )
}

async fn start_mock_upstream() -> MockCloudUpstream {
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&stream_hits);

    let app = Router::new()
        .merge(mock_auth_routes())
        .merge(mock_catalog_routes())
        .route(
            "/v1internal:generateContent",
            post(|| async {
                axum::Json(json!({
                    "response": {
                        "candidates": [{
                            "content": {
                                "parts": [{ "text": "Rust 1.85 adds edition 2024 features [1]." }]
                            },
                            "groundingMetadata": {
                                "webSearchQueries": ["rust edition 2024"],
                                "groundingChunks": [{
                                    "web": { "title": "Rust Blog", "uri": "https://blog.rust-lang.org/" }
                                }]
                            }
                        }]
                    }
                }))
            }),
        )
        .route(
            "/v1internal:streamGenerateContent",
            post(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header("Content-Type", "application/json")
                            .body(Body::from(
                                r#"{"error":{"message":"Resource has been exhausted (RATE_LIMIT_EXCEEDED)"}}"#,
                            ))
                            .unwrap()
                    } else {
                        let sse = concat!(
                            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello from Antigravity HTTP!\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
                            "data: [DONE]\n\n"
                        );
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("Content-Type", "text/event-stream")
                            .body(Body::from(sse))
                            .unwrap()
                    }
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    MockCloudUpstream {
        base_url: format!("http://{addr}"),
        stream_hits,
    }
}

pub(crate) struct TestHarness {
    _db: tempfile::TempDir,
    pub(crate) cfg_dir: tempfile::TempDir,
    pub(crate) service: Arc<AntigravityService>,
    pub(crate) state: AppState,
    pub(crate) upstream: MockCloudUpstream,
}

pub(crate) async fn setup_harness() -> TestHarness {
    let upstream = start_mock_upstream().await;
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());

    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(cfg_dir.path().join("escape.json"), "{}").unwrap();
    let home = cfg_dir.path().to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home);
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        cfg_dir.path().join("xdg").to_string_lossy().into_owned(),
    );
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());

    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: cfg_dir.path().to_path_buf(),
            env,
        })
        .unwrap(),
    );

    let endpoints = AntigravityEndpoints {
        oauth_auth_url: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
        oauth_token_url: format!("{}/token", upstream.base_url),
        oauth_userinfo_url: format!("{}/userinfo", upstream.base_url),
        antigravity_endpoint: upstream.base_url.clone(),
        gemini_cli_endpoint: upstream.base_url.clone(),
        manifest_url: format!("{}/version", upstream.base_url),
    };

    let service = Arc::new(
        AntigravityService::in_memory_for_test(
            Some(Arc::clone(&store)),
            AntigravityConfig::default(),
            endpoints,
        )
        .await
        .unwrap(),
    );

    let mut catalog = catalog_from_config(config.as_ref()).unwrap();
    service.overlay_catalog(&mut catalog);

    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 9999,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        cfg_dir.path().to_path_buf(),
    )
    .with_store(store)
    .with_config(config)
    .with_catalog(Arc::new(catalog))
    .with_antigravity(Arc::clone(&service));

    TestHarness {
        _db: db,
        cfg_dir,
        service,
        state,
        upstream,
    }
}

pub(crate) async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 21).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    (status, value)
}

pub(crate) async fn seed_account(service: &AntigravityService, email: &str, project: &str) {
    service
        .upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: format!("1//{email}|{project}"),
                refresh_token: format!("1//{email}"),
                access: format!("ya29.{project}"),
                expires: 4_000_000_000_000,
                email: Some(email.to_owned()),
                project_id: project.to_owned(),
                explicit_project_id: Some(project.to_owned()),
                managed_project_id: None,
            },
            None,
        )
        .await
        .expect("account seeded");
}

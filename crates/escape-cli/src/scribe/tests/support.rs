use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmRequest, ResolvedModel, SharedLlmClient};
use escape_store::Store;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::scribe::attach::digest_reference;

pub(super) const CATALOG: &str = r#"{
      "test": {
        "id": "test",
        "name": "Test Provider",
        "env": [],
        "models": {
          "alpha": {
            "id": "alpha",
            "type": "chat",
            "name": "Alpha",
            "release_date": "2025-01-02",
            "modalities": {"input": ["text"], "output": ["text"]},
            "capabilities": {"tools": {"supported": true}, "temperature": true},
            "limit": {"context": 100000, "output": 10000},
            "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
            "api": {
              "chat-completions": {
                "base_url": "http://unused.invalid",
                "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
              }
            }
          },
          "beta": {
            "id": "beta",
            "type": "chat",
            "name": "Beta",
            "release_date": "2025-01-02",
            "modalities": {"input": ["text"], "output": ["text"]},
            "capabilities": {"tools": {"supported": true}, "temperature": true},
            "limit": {"context": 100000, "output": 10000},
            "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
            "api": {
              "chat-completions": {
                "base_url": "http://unused.invalid",
                "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
              }
            }
          }
        }
      }
    }"#;

pub(super) fn config_at(directory: &Path, content: &str) -> ConfigService {
    ConfigService::load(
        LoadOptions::new(directory)
            .with_env("HOME", directory.to_string_lossy())
            .with_env("USERPROFILE", directory.to_string_lossy())
            .with_env(
                "XDG_CONFIG_HOME",
                directory.join("config").to_string_lossy(),
            )
            .with_env(
                "ProgramData",
                directory.join("programdata").to_string_lossy(),
            )
            .with_env(
                "ESCAPE_CONFIG",
                directory.join("missing.json").to_string_lossy(),
            )
            .with_env("ESCAPE_CONFIG_CONTENT", content),
    )
    .expect("config loads")
}

pub(super) async fn store_at(directory: &Path) -> Arc<Store> {
    Arc::new(
        Store::open(directory.join("db.sqlite"))
            .await
            .expect("store opens"),
    )
}

/// Resolution goes through the shared client (the same path `attach`
/// takes), so these tests also cover hook-provided models.
pub(super) fn resolved_reference(config: &ConfigService) -> Option<String> {
    let client = SharedLlmClient::new(escape_llm::LlmClient::new().expect("client"));
    resolved_reference_with(&client, config)
}

fn resolved_reference_with(client: &SharedLlmClient, config: &ConfigService) -> Option<String> {
    let catalog = Catalog::from_snapshot(CATALOG).expect("catalog");
    let reference = digest_reference(config)?;
    let model = client
        .resolve_model(&catalog, &reference)
        .expect("model resolves");
    Some(model.reference)
}

/// Transport hook that knows one model the startup snapshot does not, the
/// same shape as the Antigravity hook resolving discovered models.
#[derive(Debug)]
pub(super) struct LateModelHook {
    pub(super) catalog: Catalog,
}

impl escape_llm::LlmTransportHook for LateModelHook {
    fn handles(&self, _request: &LlmRequest) -> bool {
        false
    }

    fn stream(&self, _request: LlmRequest) -> escape_llm::HookStreamFuture {
        Box::pin(async {
            Err(escape_llm::LlmError::Config {
                message: "unused in this test".to_owned(),
            })
        })
    }

    fn resolve_model(&self, _catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
        self.catalog.resolve(reference).ok()
    }
}

pub(super) fn catalog_with_gamma() -> Catalog {
    let mut snapshot: Value = serde_json::from_str(CATALOG).expect("catalog json");
    let models = snapshot["test"]["models"]
        .as_object_mut()
        .expect("models object");
    let mut gamma = models["alpha"].clone();
    gamma["id"] = json!("gamma");
    gamma["name"] = json!("Gamma");
    models.insert("gamma".to_owned(), gamma);
    Catalog::from_snapshot(&snapshot.to_string()).expect("catalog")
}

/// OpenAI-compatible SSE server that records the `Authorization` header and
/// the request body, then streams two deltas.
pub(super) struct StreamProvider {
    base_url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    seen: Arc<Mutex<Vec<Option<String>>>>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct StreamState {
    bodies: Arc<Mutex<Vec<Value>>>,
    seen: Arc<Mutex<Vec<Option<String>>>>,
}

impl StreamProvider {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("listener binds");
        let address = listener.local_addr().expect("local address");
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(StreamState {
            bodies: Arc::clone(&bodies),
            seen: Arc::clone(&seen),
        });
        let app = Router::new()
            .route("/v1/chat/completions", post(stream_chat))
            .with_state(state);
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Self {
            base_url: format!("http://{address}/v1"),
            bodies,
            seen,
            shutdown: Some(tx),
            task: Some(task),
        }
    }

    pub(super) fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(super) fn bodies(&self) -> Vec<Value> {
        self.bodies.lock().expect("recorded bodies").clone()
    }

    pub(super) fn authorizations(&self) -> Vec<Option<String>> {
        self.seen.lock().expect("recorded authorizations").clone()
    }

    pub(super) async fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(mut task) = self.task.take() {
            let timed_out = tokio::time::timeout(Duration::from_secs(1), &mut task)
                .await
                .is_err();
            if timed_out {
                task.abort();
            }
        }
    }
}

impl Drop for StreamProvider {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn stream_chat(
    State(state): State<Arc<StreamState>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    state.seen.lock().expect("record authorization").push(
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    );
    state.bodies.lock().expect("record body").push(body);
    let chunks = [
        json!({
            "id": "chatcmpl-fake",
            "object": "chat.completion.chunk",
            "created": 1_700_000_000_u64,
            "model": "alpha",
            "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}],
        }),
        json!({
            "id": "chatcmpl-fake",
            "object": "chat.completion.chunk",
            "created": 1_700_000_000_u64,
            "model": "alpha",
            "choices": [{"index": 0, "delta": {"content": "focused "}, "finish_reason": null}],
        }),
        json!({
            "id": "chatcmpl-fake",
            "object": "chat.completion.chunk",
            "created": 1_700_000_000_u64,
            "model": "alpha",
            "choices": [{"index": 0, "delta": {"content": "summary"}, "finish_reason": null}],
        }),
        json!({
            "id": "chatcmpl-fake",
            "object": "chat.completion.chunk",
            "created": 1_700_000_000_u64,
            "model": "alpha",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
        }),
    ];
    let mut body = String::new();
    for chunk in chunks {
        let _ = write!(body, "data: {chunk}\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/event-stream"),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

pub(super) fn catalog_pointed_at(base_url: &str) -> Catalog {
    let snapshot = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": [],
            "models": {
                "alpha": {
                    "id": "alpha",
                    "type": "chat",
                    "name": "Alpha",
                    "release_date": "2025-01-02",
                    "modalities": {"input": ["text"], "output": ["text"]},
                    "capabilities": {"tools": {"supported": true}, "temperature": true},
                    "limit": {"context": 100_000, "output": 10_000},
                    "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
                    "api": {
                        "chat-completions": {
                            "base_url": base_url,
                            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
                        }
                    }
                }
            }
        }
    });
    Catalog::from_snapshot(&snapshot.to_string()).expect("catalog")
}

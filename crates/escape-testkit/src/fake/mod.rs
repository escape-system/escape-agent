//! A scripted multi-protocol SSE provider (`OpenAI` Chat, Anthropic Messages, Gemini).

use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::post;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

mod bodies;
mod script;
#[cfg(test)]
mod tests;

use script::{anthropic_messages, gemini_generate, openai_chat};

/// Response script for [`FakeProvider`].
#[derive(Debug, Clone)]
pub enum Script {
    /// Text streamed across two deltas followed by a stop finish and usage.
    Text(String),
    /// Emit a tool call on the first turn; once the transcript contains a tool
    /// result for the active wire protocol, respond with `text`.
    ToolThenText {
        tool: String,
        arguments: Value,
        text: String,
    },
    /// Stream partial content and close cleanly without any completion/finish
    /// marker, exercising premature-EOF handling in `escape-llm`.
    PrematureEof,
    /// Answer the first request with HTTP `status` and a `Retry-After` header,
    /// then replay `then` on all subsequent requests.
    RetryAfterOnce {
        status: u16,
        retry_after_secs: u64,
        then: Box<Script>,
    },
    /// Answer every request with a non-2xx status.
    Error(u16),
    /// Send SSE headers and then never write a chunk.
    Stall,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum WireProtocol {
    OpenAi,
    Anthropic,
    Gemini,
}

#[derive(Debug)]
pub(super) struct FakeState {
    pub(super) script: Script,
    pub(super) requests: Arc<Mutex<Vec<Value>>>,
    pub(super) hits: AtomicUsize,
}

/// An ephemeral loopback HTTP server implementing `OpenAI` `/v1/chat/completions`,
/// Anthropic `/v1/messages`, and Gemini `/v1beta/models/*:streamGenerateContent`.
#[derive(Debug)]
pub struct FakeProvider {
    base_url: String,
    gemini_base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl FakeProvider {
    /// Bind an ephemeral port and start serving `script`.
    ///
    /// # Errors
    ///
    /// Returns an error when the listener cannot be bound.
    pub async fn start(script: Script) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let address = listener.local_addr()?;
        let state = Arc::new(FakeState {
            script,
            requests: Arc::new(Mutex::new(Vec::new())),
            hits: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/v1/chat/completions", post(openai_chat))
            .route("/chat/completions", post(openai_chat))
            .route("/v1/messages", post(anthropic_messages))
            .route("/messages", post(anthropic_messages))
            .route("/v1beta/models/{model_action}", post(gemini_generate))
            .route("/v1/models/{model_action}", post(gemini_generate))
            .route("/models/{model_action}", post(gemini_generate))
            .with_state(Arc::clone(&state));
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Ok(Self {
            base_url: format!("http://{address}/v1"),
            gemini_base_url: format!("http://{address}/v1beta"),
            requests: Arc::clone(&state.requests),
            shutdown: Some(tx),
            task: Some(task),
        })
    }

    /// Base URL (`.../v1`) for `OpenAI` and Anthropic providers.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Base URL (`.../v1beta`) for Gemini `streamGenerateContent` providers.
    #[must_use]
    pub fn gemini_base_url(&self) -> &str {
        &self.gemini_base_url
    }

    /// Request bodies captured so far, in arrival order.
    #[must_use]
    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().expect("fake requests").clone()
    }

    /// Stop accepting connections and wait for the server task.
    pub async fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(mut task) = self.task.take() {
            let timed_out = tokio::time::timeout(std::time::Duration::from_secs(1), &mut task)
                .await
                .is_err();
            if timed_out {
                task.abort();
            }
        }
    }
}

impl Drop for FakeProvider {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

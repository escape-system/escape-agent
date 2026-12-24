//! Streamable HTTP MCP transport: POST JSON with JSON or SSE responses.
//!
//! Implements session ids (`Mcp-Session-Id`), resumable standalone streams
//! (`Last-Event-ID`), expiry detection (404, or 400 "Server not initialized"
//! when a session was in use) and the upstream transient-retry policy.

mod wire;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;
use url::Url;

use crate::error::{McpError, McpResult};
use crate::protocol::{Message, Notification, Request, RequestId};
use crate::transport::{
    Transport, TransportEventHandler, TransportFactory, parse_retry_after, with_retries,
};

/// Maximum bytes read from one HTTP response body.
pub(super) const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Error bodies are truncated to this many bytes.
pub(super) const ERROR_BODY_BYTES: usize = 8 * 1024;
/// DELETE timeout during shutdown.
const TERMINATE_TIMEOUT: Duration = Duration::from_secs(1);
/// Timeout for posting notifications and responses to server requests.
pub(super) const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for posting `notifications/cancelled` after a caller timeout.
const CANCEL_TIMEOUT: Duration = Duration::from_millis(500);
/// Initial reconnect delay after a standalone GET SSE stream hits clean EOF.
const EVENT_STREAM_RECONNECT_BASE: Duration = Duration::from_millis(250);
/// Maximum reconnect delay for the standalone GET SSE stream.
const EVENT_STREAM_RECONNECT_MAX: Duration = Duration::from_secs(5);
/// If a GET stream stayed open this long before EOF, reset reconnect backoff.
pub(super) const EVENT_STREAM_RESET_AFTER: Duration = Duration::from_secs(5);
/// Maximum concurrent server-initiated request handler tasks.
pub(super) const MAX_INBOUND_REQUESTS: usize = 32;
/// Bounded queue depth for server-initiated requests waiting for a slot.
pub(super) const INBOUND_REQUEST_CAPACITY: usize = 64;
/// Bounded queue depth for serialized server-initiated notifications.
pub(super) const INBOUND_NOTIFICATION_CAPACITY: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamExit {
    Shutdown,
    Unsupported,
    Eof { made_progress: bool },
}

#[derive(Clone)]
pub(super) struct InboundDispatcher {
    pub(super) notif_tx: mpsc::Sender<Notification>,
    pub(super) req_tx: mpsc::Sender<Request>,
}

/// Options for a streamable HTTP connection.
#[derive(Debug, Clone)]
pub struct HttpOptions {
    /// Server name for logs and errors.
    pub server: String,
    /// Configured endpoint URL.
    pub url: Url,
    /// Extra headers from config (already placeholder-expanded).
    pub headers: BTreeMap<String, String>,
    /// Protocol revision for the `MCP-Protocol-Version` header.
    pub protocol_version: Option<String>,
}

/// Streamable HTTP transport.
pub struct HttpTransport {
    pub(super) server: String,
    http: reqwest::Client,
    url: Url,
    headers: HeaderMap,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    pub(super) last_event_id: Mutex<Option<String>>,
    next_id: AtomicI64,
    handler: RwLock<Option<Arc<dyn TransportEventHandler>>>,
    pub(super) closed: AtomicBool,
    stream_started: AtomicBool,
    pub(super) stream_unsupported: AtomicBool,
    pub(super) closed_tx: tokio::sync::watch::Sender<bool>,
    pub(super) inbound: Mutex<Option<InboundDispatcher>>,
    pub(super) self_ref: Mutex<Weak<Self>>,
}

impl std::fmt::Debug for HttpTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpTransport")
            .field("server", &self.server)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl HttpTransport {
    /// Builds a transport (does not connect).
    pub fn new(options: HttpOptions) -> McpResult<Arc<Self>> {
        if !matches!(options.url.scheme(), "http" | "https") {
            return Err(McpError::Config(format!(
                "MCP URL for {} must use http or https",
                options.server
            )));
        }
        let mut headers = HeaderMap::new();
        for (name, value) in &options.headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                McpError::Config(format!("invalid header name {name:?}: {error}"))
            })?;
            let value = HeaderValue::from_str(value)
                .map_err(|error| McpError::Config(format!("invalid header value: {error}")))?;
            headers.insert(name, value);
        }
        let http = reqwest::Client::builder()
            .user_agent(format!("escape-agent/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| McpError::Transport(error.to_string()))?;
        let (closed_tx, _) = tokio::sync::watch::channel(false);
        let transport = Arc::new(Self {
            server: options.server,
            http,
            url: options.url,
            headers,
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(options.protocol_version),
            last_event_id: Mutex::new(None),
            next_id: AtomicI64::new(0),
            handler: RwLock::new(None),
            closed: AtomicBool::new(false),
            stream_started: AtomicBool::new(false),
            stream_unsupported: AtomicBool::new(false),
            closed_tx,
            inbound: Mutex::new(None),
            self_ref: Mutex::new(Weak::new()),
        });
        *lock(&transport.self_ref) = Arc::downgrade(&transport);
        Ok(transport)
    }

    pub(super) fn handler(&self) -> Option<Arc<dyn TransportEventHandler>> {
        self.handler
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn session_snapshot(&self) -> Option<String> {
        lock(&self.session_id).clone()
    }

    pub(super) fn build(&self, method: Method) -> reqwest::RequestBuilder {
        let mut request = self.http.request(method, self.url.clone());
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(session) = self.session_snapshot() {
            request = request.header("Mcp-Session-Id", session);
        }
        if let Some(version) = lock(&self.protocol_version).as_deref() {
            request = request.header("MCP-Protocol-Version", version);
        }
        request
    }

    pub(super) fn send_failure(
        &self,
        status: StatusCode,
        body: String,
        headers: Option<&HeaderMap>,
    ) -> McpError {
        let session = headers
            .and_then(|headers| headers.get("mcp-session-id"))
            .is_some()
            || self.session_snapshot().is_some();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return McpError::NeedsAuth {
                server: self.server.clone(),
                message: format!("HTTP {status}: {body}"),
            };
        }
        if session
            && (status == StatusCode::NOT_FOUND
                || (status == StatusCode::BAD_REQUEST && body.contains("Server not initialized")))
        {
            return McpError::SessionExpired;
        }
        McpError::Http {
            status: status.as_u16(),
            body,
            retry_after: headers.and_then(|headers| {
                parse_retry_after(
                    headers
                        .get("retry-after")
                        .and_then(|value| value.to_str().ok()),
                )
            }),
        }
    }

    pub(super) async fn read_capped(
        &self,
        response: reqwest::Response,
        limit: usize,
    ) -> McpResult<String> {
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| McpError::Network(error.to_string()))?;
            if body.len() + chunk.len() > limit {
                let take = limit.saturating_sub(body.len());
                body.extend_from_slice(&chunk[..take]);
                break;
            }
            body.extend_from_slice(&chunk);
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    pub(super) fn record_session(&self, headers: &HeaderMap) {
        if let Some(value) = headers
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        {
            *lock(&self.session_id) = Some(value.to_owned());
        }
    }

    fn next_request_id(&self) -> RequestId {
        RequestId::Number(self.next_id.fetch_add(1, Ordering::SeqCst) + 1)
    }

    /// Starts the standalone GET stream once the session and protocol version
    /// exist. No-op before initialization and after shutdown.
    fn ensure_stream(&self) {
        if self.closed.load(Ordering::SeqCst)
            || self.stream_unsupported.load(Ordering::Acquire)
            || lock(&self.protocol_version).is_none()
        {
            return;
        }
        if let Some(transport) = lock(&self.self_ref).upgrade() {
            transport.spawn_event_stream();
        }
    }

    fn spawn_event_stream(self: &Arc<Self>) {
        if self.stream_started.swap(true, Ordering::SeqCst) || self.closed.load(Ordering::SeqCst) {
            return;
        }
        let transport = self.clone();
        tokio::spawn(async move {
            let mut attempt: u32 = 0;
            loop {
                if transport.closed.load(Ordering::SeqCst)
                    || transport.stream_unsupported.load(Ordering::Acquire)
                {
                    break;
                }
                match transport.event_stream().await {
                    Ok(StreamExit::Shutdown | StreamExit::Unsupported) => break,
                    Ok(StreamExit::Eof { made_progress }) => {
                        if transport.closed.load(Ordering::SeqCst) {
                            break;
                        }
                        if made_progress {
                            attempt = 0;
                        }
                        let delay = EVENT_STREAM_RECONNECT_BASE
                            .saturating_mul(1_u32 << attempt.min(5))
                            .min(EVENT_STREAM_RECONNECT_MAX);
                        attempt = attempt.saturating_add(1).min(5);
                        let mut closed_rx = transport.closed_tx.subscribe();
                        if *closed_rx.borrow() {
                            break;
                        }
                        tracing::debug!(
                            server = %transport.server,
                            ?delay,
                            "MCP event stream reached EOF; reconnecting"
                        );
                        tokio::select! {
                            biased;
                            _ = closed_rx.changed() => break,
                            () = tokio::time::sleep(delay) => {}
                        }
                    }
                    Err(error) => {
                        if !transport.closed.load(Ordering::SeqCst)
                            && let Some(handler) = transport.handler()
                        {
                            handler
                                .on_close(format!("MCP event stream ended: {error}"))
                                .await;
                        }
                        break;
                    }
                }
            }
            transport.stream_started.store(false, Ordering::SeqCst);
        });
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> McpResult<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        self.ensure_stream();
        let id = self.next_request_id();
        let body = Message::Request(Request::new(id.clone(), method, params)).to_line()?;
        let deadline = Instant::now() + timeout;
        let value = with_retries(deadline, timeout, |remaining| {
            let body = body.clone();
            let id = id.clone();
            async move { self.post_raw(body, remaining, Some(&id)).await }
        })
        .await;
        match value {
            Ok(value) => Ok(value),
            Err(McpError::Timeout(elapsed)) => {
                let cancelled = Notification::new(
                    "notifications/cancelled",
                    Some(serde_json::json!({
                        "requestId": id,
                        "reason": format!("request timed out after {elapsed:?}"),
                    })),
                );
                let _ = self
                    .post_one_way_timeout(Message::Notification(cancelled), CANCEL_TIMEOUT)
                    .await;
                Err(McpError::Timeout(elapsed))
            }
            Err(error) => Err(error),
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> McpResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        self.post_one_way(Message::Notification(Notification::new(method, params)))
            .await?;
        self.ensure_stream();
        Ok(())
    }

    fn set_event_handler(&self, handler: Arc<dyn TransportEventHandler>) {
        *self
            .handler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handler);
    }

    fn set_protocol_version(&self, version: &str) {
        *lock(&self.protocol_version) = Some(version.to_owned());
    }

    fn session_id(&self) -> Option<String> {
        self.session_snapshot()
    }

    async fn shutdown(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.closed_tx.send(true);
        lock(&self.inbound).take();
        let session = self.session_snapshot();
        if session.is_some() {
            let request = self.build(Method::DELETE);
            let _ = tokio::time::timeout(TERMINATE_TIMEOUT, request.send()).await;
        }
    }
}

/// Builds fresh HTTP transports for reconnect.
#[derive(Debug)]
pub struct HttpFactory {
    options: HttpOptions,
}

impl HttpFactory {
    /// Creates a factory from HTTP options.
    #[must_use]
    pub fn new(options: HttpOptions) -> Self {
        Self { options }
    }
}

#[async_trait]
impl TransportFactory for HttpFactory {
    async fn create(&self) -> McpResult<Arc<dyn Transport>> {
        HttpTransport::new(self.options.clone()).map(|transport| transport as Arc<dyn Transport>)
    }
}

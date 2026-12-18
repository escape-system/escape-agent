use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot};

use super::super::client::AcpClientHandler;
use super::super::error::{AcpError, Result};
use super::super::process::RuntimeProcess;
use super::super::protocol::{
    Incoming, NewlineDecoder, Notification, Request, RequestId, RequestPermissionParams, Response,
    RpcErrorObject, SessionUpdateNotification, codes,
};
use super::{AUTH_BROWSER_MARKER, AUTH_STDOUT_PREFIX, SessionUpdateEvent};

const EVENT_CAPACITY: usize = 2048;
const MAX_CONCURRENT_DISPATCH: usize = 128;

#[derive(Debug)]
enum Outgoing {
    Line(Vec<u8>),
    Close,
}

#[derive(Debug)]
struct Shared {
    tx: mpsc::Sender<Outgoing>,
    pending: Mutex<HashMap<RequestId, oneshot::Sender<Result<Value>>>>,
    next_id: AtomicI64,
    handler: Arc<dyn AcpClientHandler>,
    updates: broadcast::Sender<SessionUpdateEvent>,
    closed: AtomicBool,
    close_notified: AtomicBool,
    stderr: Mutex<Vec<u8>>,
    auth_url_tx: Option<mpsc::UnboundedSender<String>>,
    dispatch_permits: Arc<Semaphore>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Shared {
    fn fail_pending(&self, make: impl Fn() -> AcpError) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        for (_, sender) in pending {
            let _ = sender.send(Err(make()));
        }
    }

    async fn send(&self, message: &Incoming) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(AcpError::Closed);
        }
        let line = message.to_line()?;
        self.tx
            .send(Outgoing::Line(line))
            .await
            .map_err(|_| AcpError::Closed)
    }

    fn try_send(&self, message: &Incoming) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(AcpError::Closed);
        }
        let line = message.to_line()?;
        self.tx
            .try_send(Outgoing::Line(line))
            .map_err(|_| AcpError::Closed)
    }

    fn push_stderr(&self, chunk: &[u8]) {
        const TAIL: usize = 1_000;
        let mut tail = lock(&self.stderr);
        tail.extend_from_slice(chunk);
        let excess = tail.len().saturating_sub(TAIL);
        if excess > 0 {
            tail.drain(..excess);
        }
    }

    fn stderr_tail(&self) -> String {
        String::from_utf8_lossy(&lock(&self.stderr))
            .trim()
            .to_owned()
    }
}

/// The low-level connection: requests, notifications and event fan-out.
#[derive(Debug, Clone)]
pub struct AcpConnection {
    shared: Arc<Shared>,
}

impl AcpConnection {
    /// Starts the reader/writer/stderr tasks on an already spawned process.
    ///
    /// The process handle itself stays with the caller (see [`super::AcpClient`]),
    /// which owns it for the lifetime of the connection.
    pub fn start(process: &mut RuntimeProcess, handler: Arc<dyn AcpClientHandler>) -> Result<Self> {
        Self::start_with_auth_urls(process, handler, None)
    }

    /// Starts reader/writer/stderr tasks, forwarding any OAuth links printed on
    /// stdout/stderr into `auth_url_tx`.
    pub fn start_with_auth_urls(
        process: &mut RuntimeProcess,
        handler: Arc<dyn AcpClientHandler>,
        auth_url_tx: Option<mpsc::UnboundedSender<String>>,
    ) -> Result<Self> {
        let stdin = process
            .take_stdin()
            .ok_or_else(|| AcpError::Transport("child stdin unavailable".to_owned()))?;
        let stdout = process
            .take_stdout()
            .ok_or_else(|| AcpError::Transport("child stdout unavailable".to_owned()))?;
        let stderr = process.take_stderr();
        let (tx, rx) = mpsc::channel(64);
        let (updates, _) = broadcast::channel(EVENT_CAPACITY);
        let shared = Arc::new(Shared {
            tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            handler,
            updates,
            closed: AtomicBool::new(false),
            close_notified: AtomicBool::new(false),
            stderr: Mutex::new(Vec::new()),
            auth_url_tx,
            dispatch_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_DISPATCH)),
        });
        tokio::spawn(writer_loop(stdin, rx, Arc::clone(&shared)));
        if let Some(stderr) = stderr {
            let shared = Arc::clone(&shared);
            tokio::spawn(async move {
                let mut stderr = stderr;
                let mut buffer = [0_u8; 4096];
                let mut pending = String::new();
                while let Ok(read) = stderr.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    shared.push_stderr(&buffer[..read]);
                    if shared.auth_url_tx.is_some() {
                        pending.push_str(&String::from_utf8_lossy(&buffer[..read]));
                        while let Some(idx) = pending.find('\n') {
                            let line = pending[..idx].trim_end_matches('\r').to_owned();
                            pending.drain(..=idx);
                            maybe_forward_auth_line(&shared, &line);
                        }
                        if pending.len() > 32 * 1024 {
                            pending.clear();
                        }
                    }
                }
                if shared.auth_url_tx.is_some() && !pending.trim().is_empty() {
                    maybe_forward_auth_line(&shared, pending.trim_end_matches('\r'));
                }
            });
        }
        tokio::spawn(reader_loop(Arc::clone(&shared), stdout));
        Ok(Self { shared })
    }

    /// Subscribes to `session/update` notifications.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<SessionUpdateEvent> {
        self.shared.updates.subscribe()
    }

    /// Sends a request and waits for its response.
    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let id = RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let (tx, rx) = oneshot::channel();
        lock(&self.shared.pending).insert(id.clone(), tx);
        let request = Incoming::Request(Request::new(id.clone(), method, params));
        if let Err(error) = self.shared.send(&request).await {
            lock(&self.shared.pending).remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AcpError::Closed),
            Err(_) => {
                lock(&self.shared.pending).remove(&id);
                let cancel = Incoming::Notification(Notification::new(
                    "$/cancel_request",
                    Some(json!({"requestId": id})),
                ));
                let _ = self.shared.try_send(&cancel);
                Err(AcpError::Timeout(timeout))
            }
        }
    }

    /// Sends a notification.
    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        self.shared
            .send(&Incoming::Notification(Notification::new(method, params)))
            .await
    }

    /// Whether the connection is closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    /// Lossy tail of the runtime's stderr, kept for exit diagnostics.
    #[must_use]
    pub fn stderr_tail(&self) -> String {
        self.shared.stderr_tail()
    }

    /// Closes the writer and fails every pending request.
    pub async fn close(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.shared.tx.send(Outgoing::Close).await;
        self.shared.fail_pending(|| AcpError::Closed);
    }
}

async fn writer_loop(mut stdin: ChildStdin, mut rx: mpsc::Receiver<Outgoing>, shared: Arc<Shared>) {
    let mut write_failed = false;
    while let Some(item) = rx.recv().await {
        match item {
            Outgoing::Line(line) => {
                if stdin.write_all(&line).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    write_failed = true;
                    break;
                }
            }
            Outgoing::Close => break,
        }
    }
    drop(stdin);
    if write_failed && !shared.closed.swap(true, Ordering::SeqCst) {
        shared.fail_pending(|| AcpError::Transport("ACP stdin closed or write failed".to_owned()));
    }
}

async fn reader_loop(shared: Arc<Shared>, mut stdout: tokio::process::ChildStdout) {
    let mut decoder = NewlineDecoder::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match stdout.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                shared
                    .handler
                    .on_error(&format!("ACP stdout read failed: {error}"));
                break;
            }
        };
        let (frames, capped) = decoder.feed(&buffer[..read]);
        if let Some(error) = capped {
            shared.handler.on_error(&error.to_string());
        }
        for frame in frames {
            let text = String::from_utf8_lossy(&frame);
            if maybe_forward_auth_line(&shared, &text) {
                continue;
            }
            match Incoming::parse(&text) {
                Ok(message) => dispatch(&shared, message),
                Err(error) => shared
                    .handler
                    .on_error(&format!("invalid ACP frame: {error}")),
            }
        }
    }
    if shared.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    let reason = if shared.stderr_tail().is_empty() {
        "ACP agent process exited".to_owned()
    } else {
        format!("ACP agent process exited: {}", shared.stderr_tail())
    };
    shared.fail_pending(|| AcpError::Exited(reason.clone()));
    if !shared.close_notified.swap(true, Ordering::SeqCst) {
        shared.handler.on_error(&reason);
    }
}

fn dispatch(shared: &Arc<Shared>, message: Incoming) {
    match message {
        Incoming::Response(response) => {
            let Some(sender) = lock(&shared.pending).remove(&response.id) else {
                tracing::debug!(id = %response.id, "unmatched ACP response");
                return;
            };
            let result = match (response.result, response.error) {
                (_, Some(error)) => Err(AcpError::from_rpc(error.code, error.message, error.data)),
                (Some(result), None) => Ok(result),
                (None, None) => Err(AcpError::Protocol(
                    "response has neither result nor error".to_owned(),
                )),
            };
            let _ = sender.send(result);
        }
        Incoming::Notification(notification) => {
            if notification.method == "session/update" {
                match notification.params {
                    Some(params) => {
                        match serde_json::from_value::<SessionUpdateNotification>(params) {
                            Ok(parsed) => {
                                let _ = shared.updates.send(SessionUpdateEvent {
                                    session_id: parsed.session_id,
                                    update: parsed.update,
                                });
                            }
                            Err(error) => shared
                                .handler
                                .on_error(&format!("invalid session/update: {error}")),
                        }
                    }
                    None => shared.handler.on_error("session/update without params"),
                }
                return;
            }
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let Ok(_permit) = Arc::clone(&shared.dispatch_permits).acquire_owned().await else {
                    return;
                };
                let params = notification.params.unwrap_or(Value::Null);
                shared
                    .handler
                    .notification(&notification.method, params)
                    .await;
            });
        }
        Incoming::Request(request) => {
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let Ok(_permit) = Arc::clone(&shared.dispatch_permits).acquire_owned().await else {
                    return;
                };
                let response = handle_agent_request(&shared, &request).await;
                let _ = shared.send(&Incoming::Response(response)).await;
            });
        }
    }
}

async fn handle_agent_request(shared: &Arc<Shared>, request: &Request) -> Response {
    let params = request.params.clone().unwrap_or(Value::Null);
    let handler = &shared.handler;
    let result = match request.method.as_str() {
        "session/request_permission" => {
            match serde_json::from_value::<RequestPermissionParams>(params) {
                Ok(params) => handler
                    .request_permission(params)
                    .await
                    .and_then(|result| Ok(serde_json::to_value(result)?)),
                Err(error) => Err(AcpError::InvalidParams(error.to_string())),
            }
        }
        "fs/read_text_file" => {
            let Some(path) = params.get("path").and_then(Value::as_str) else {
                return Response::failure(
                    request.id.clone(),
                    RpcErrorObject {
                        code: codes::INVALID_PARAMS,
                        message: "missing or non-string 'path' in fs/read_text_file".to_owned(),
                        data: None,
                    },
                );
            };
            let line = params
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            handler
                .read_text_file(path, line, limit)
                .await
                .map(|content| json!({ "content": content }))
        }
        "fs/write_text_file" => {
            let Some(path) = params.get("path").and_then(Value::as_str) else {
                return Response::failure(
                    request.id.clone(),
                    RpcErrorObject {
                        code: codes::INVALID_PARAMS,
                        message: "missing or non-string 'path' in fs/write_text_file".to_owned(),
                        data: None,
                    },
                );
            };
            let Some(content) = params.get("content").and_then(Value::as_str) else {
                return Response::failure(
                    request.id.clone(),
                    RpcErrorObject {
                        code: codes::INVALID_PARAMS,
                        message: "missing or non-string 'content' in fs/write_text_file".to_owned(),
                        data: None,
                    },
                );
            };
            handler
                .write_text_file(path, content)
                .await
                .map(|()| json!({}))
        }
        "elicitation/create" => handler.elicit(params).await,
        other => Err(AcpError::MethodNotFound(other.to_owned())),
    };
    match result {
        Ok(value) => Response::success(request.id.clone(), value),
        Err(error) => {
            let (code, message) = match &error {
                AcpError::Unsupported(_) | AcpError::InvalidParams(_) => {
                    (codes::INVALID_PARAMS, error.to_string())
                }
                AcpError::MethodNotFound(_) => (codes::METHOD_NOT_FOUND, error.to_string()),
                _ => (codes::INTERNAL_ERROR, error.to_string()),
            };
            Response::failure(
                request.id.clone(),
                RpcErrorObject {
                    code,
                    message,
                    data: None,
                },
            )
        }
    }
}

fn maybe_forward_auth_line(shared: &Shared, line: &str) -> bool {
    let trimmed = line.trim_end_matches('\r');
    let extracted = if let Some(rest) = trimmed.strip_prefix(AUTH_STDOUT_PREFIX) {
        Some(rest.trim().to_owned())
    } else if let Some(rest) = trimmed.strip_prefix(AUTH_BROWSER_MARKER) {
        serde_json::from_str::<String>(rest.trim()).ok()
    } else {
        None
    };
    let Some(url) = extracted else {
        return false;
    };
    if let Some(tx) = &shared.auth_url_tx {
        let _ = tx.send(url);
    }
    true
}

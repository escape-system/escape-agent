//! stdio MCP transport: newline-delimited JSON over a child process.
//!
//! The child runs with a private process group on Unix so shutdown can signal
//! the whole tree; on Windows `taskkill /T` does the same. stderr is drained
//! continuously and the last 1 KiB is kept for exit diagnostics.

mod command;
mod io;

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use crate::error::{McpError, McpResult};
use crate::protocol::{Message, Notification, Request, RequestId};
use crate::transport::{Transport, TransportEventHandler, TransportFactory};

use io::{kill_tree, reader_loop, stderr_loop, writer_loop};

/// Grace period for a child to exit after stdin closes.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// SIGTERM to SIGKILL escalation delay.
const FORCE_KILL_AFTER: Duration = Duration::from_secs(2);
/// How long to wait for the exit code after stdout closes.
pub(super) const EXIT_WAIT: Duration = Duration::from_secs(1);
/// Outgoing frame queue depth (upstream: 64).
const OUTGOING_CAPACITY: usize = 64;
/// stderr bytes retained for diagnostics.
const STDERR_TAIL: usize = 1_000;

/// Options for spawning a stdio server.
#[derive(Debug, Clone)]
pub struct StdioOptions {
    /// Server name, used only for logs and diagnostics.
    pub server: String,
    /// `command[0]` is the executable; the rest are arguments.
    pub command: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Explicit environment variables; the host environment is inherited.
    pub environment: BTreeMap<String, String>,
}

#[derive(Debug)]
pub(super) enum Outgoing {
    Line(Vec<u8>),
    Close,
}

#[derive(Debug)]
pub(super) struct Shared {
    pub(super) server: String,
    tx: mpsc::Sender<Outgoing>,
    pub(super) pending: Mutex<HashMap<RequestId, oneshot::Sender<McpResult<Value>>>>,
    next_id: AtomicI64,
    handler: RwLock<Option<Arc<dyn TransportEventHandler>>>,
    stderr: Mutex<Vec<u8>>,
    pub(super) process: Mutex<Option<Child>>,
    pub(super) closed: AtomicBool,
    pub(super) close_notified: AtomicBool,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Reads an environment override from the explicit server environment map.
/// Windows variable names are ASCII case-insensitive.
fn explicit_env(environment: &BTreeMap<String, String>, key: &str) -> Option<OsString> {
    command::find_env(
        environment
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
        key,
        cfg!(windows),
    )
    .map(OsString::from)
}

impl Shared {
    pub(super) fn handler(&self) -> Option<Arc<dyn TransportEventHandler>> {
        self.handler
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn fail_pending(&self, make: impl Fn() -> McpError) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        for (_, sender) in pending {
            let _ = sender.send(Err(make()));
        }
    }

    pub(super) fn stderr_tail(&self) -> String {
        let bytes = lock(&self.stderr).clone();
        String::from_utf8_lossy(&bytes).trim().to_owned()
    }

    pub(super) fn push_stderr(&self, chunk: &[u8]) {
        let mut tail = lock(&self.stderr);
        tail.extend_from_slice(chunk);
        let excess = tail.len().saturating_sub(STDERR_TAIL);
        if excess > 0 {
            tail.drain(..excess);
        }
    }

    pub(super) async fn send_message(&self, message: &Message) -> McpResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        let line = message.to_line()?;
        self.tx
            .send(Outgoing::Line(line))
            .await
            .map_err(|_| McpError::Closed)
    }
}

/// A stdio transport.
#[derive(Debug)]
pub struct StdioTransport {
    shared: Arc<Shared>,
}

impl StdioTransport {
    /// Spawns the child process and its reader/writer/stderr tasks.
    pub fn spawn(options: StdioOptions) -> McpResult<Arc<Self>> {
        let Some(program) = options.command.first() else {
            return Err(McpError::Config("empty command".to_owned()));
        };
        let path = explicit_env(&options.environment, "PATH").or_else(|| std::env::var_os("PATH"));
        let pathext = explicit_env(&options.environment, "PATHEXT")
            .map(|value| value.to_string_lossy().into_owned())
            .or_else(|| std::env::var("PATHEXT").ok());
        let comspec = std::env::var("COMSPEC").ok();
        let plan = command::plan_launch(
            program,
            &options.command[1..],
            path.as_deref(),
            pathext.as_deref(),
            comspec.as_deref(),
            cfg!(windows),
        )
        .map_err(|message| McpError::Transport(format!("failed to launch {program}: {message}")))?;
        let mut command = Command::new(&plan.program);
        if let Some(raw) = &plan.raw_cmd_line {
            #[cfg(windows)]
            command.raw_arg(raw);
            #[cfg(not(windows))]
            let _ = raw;
        } else {
            command.args(&plan.args);
        }
        command
            .current_dir(&options.cwd)
            .envs(&options.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if program == "escape-agent" {
            command.env("BUN_BE_BUN", "1");
        }
        #[cfg(unix)]
        {
            // Own process group: the whole tree can be signalled on shutdown.
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command.spawn().map_err(|error| {
            McpError::Transport(format!(
                "failed to spawn {}: {error}",
                options.command.join(" ")
            ))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Transport("child stdin unavailable".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Transport("child stdout unavailable".to_owned()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| McpError::Transport("child stderr unavailable".to_owned()))?;

        let (tx, rx) = mpsc::channel(OUTGOING_CAPACITY);
        let shared = Arc::new(Shared {
            server: options.server,
            tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            handler: RwLock::new(None),
            stderr: Mutex::new(Vec::new()),
            process: Mutex::new(Some(child)),
            closed: AtomicBool::new(false),
            close_notified: AtomicBool::new(false),
        });

        tokio::spawn(writer_loop(stdin, rx));
        tokio::spawn(stderr_loop(shared.clone(), stderr));
        tokio::spawn(reader_loop(shared.clone(), stdout));
        Ok(Arc::new(Self { shared }))
    }

    fn request_id(&self) -> RequestId {
        RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        if let Some(mut child) = lock(&self.shared.process).take() {
            kill_tree(&mut child);
        }
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> McpResult<Value> {
        let id = self.request_id();
        let (tx, rx) = oneshot::channel();
        lock(&self.shared.pending).insert(id.clone(), tx);
        let request = Message::Request(Request::new(id.clone(), method, params));
        if let Err(error) = self.shared.send_message(&request).await {
            lock(&self.shared.pending).remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(McpError::Closed),
            Err(_) => {
                lock(&self.shared.pending).remove(&id);
                let cancelled = Notification::new(
                    "notifications/cancelled",
                    Some(serde_json::json!({
                        "requestId": id,
                        "reason": format!("request timed out after {timeout:?}"),
                    })),
                );
                let _ = self
                    .shared
                    .send_message(&Message::Notification(cancelled))
                    .await;
                Err(McpError::Timeout(timeout))
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> McpResult<()> {
        self.shared
            .send_message(&Message::Notification(Notification::new(method, params)))
            .await
    }

    fn set_event_handler(&self, handler: Arc<dyn TransportEventHandler>) {
        *self
            .shared
            .handler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handler);
    }

    fn pid(&self) -> Option<u32> {
        lock(&self.shared.process).as_ref().and_then(Child::id)
    }

    async fn shutdown(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.shared.tx.send(Outgoing::Close).await;
        let child = lock(&self.shared.process).take();
        if let Some(mut child) = child
            && tokio::time::timeout(CLOSE_GRACE, child.wait())
                .await
                .is_err()
        {
            kill_tree(&mut child);
            let _ = tokio::time::timeout(FORCE_KILL_AFTER, child.wait()).await;
        }
        self.shared.fail_pending(|| McpError::Closed);
    }
}

/// Builds fresh stdio transports for reconnect.
#[derive(Debug)]
pub struct StdioFactory {
    options: StdioOptions,
}

impl StdioFactory {
    /// Creates a factory from spawn options.
    #[must_use]
    pub fn new(options: StdioOptions) -> Self {
        Self { options }
    }
}

#[async_trait]
impl TransportFactory for StdioFactory {
    async fn create(&self) -> McpResult<Arc<dyn Transport>> {
        let transport = StdioTransport::spawn(self.options.clone())?;
        Ok(transport)
    }
}

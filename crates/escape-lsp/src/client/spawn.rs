//! Process spawn: child fork, pipes, reader loops and the initialize handshake.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::Instant;

use parking_lot::Mutex as SyncMutex;
use serde_json::Value;
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;

use crate::diagnostics::DiagnosticsCache;
use crate::error::LspError;
use crate::rpc::FrameReader;
use crate::uri::path_to_uri;

use super::io::{SERVER_RESPONSE_QUEUE_CAPACITY, read_loop, response_writer_loop, stderr_loop};
use super::types::SpawnRequest;
use super::{Inner, LspClient};

impl LspClient {
    /// Spawn the child and complete the `initialize` handshake.
    pub async fn spawn(request: SpawnRequest) -> Result<Self, LspError> {
        let SpawnRequest {
            server,
            root,
            argv,
            events,
            init_timeout,
            request_timeout,
            diagnostics_wait,
        } = request;
        let mut command = build_command(&server, &argv, &root)?;

        let mut child = command.spawn().map_err(|error| LspError::Spawn {
            server: server.id.clone(),
            message: error.to_string(),
            missing: error.kind() == std::io::ErrorKind::NotFound,
        })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let pid = child.id();

        let (diag_seq, _) = watch::channel(HashMap::new());
        let (stopped, _) = watch::channel(false);
        let (response_tx, response_rx) = if stdin.is_some() {
            let (tx, rx) = mpsc::channel(SERVER_RESPONSE_QUEUE_CAPACITY);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let root_uri = path_to_uri(&root);
        let settings = server.initialization.clone().unwrap_or(Value::Null);
        let inner = Arc::new(Inner {
            server_id: server.id.clone(),
            server_name: server.name.clone(),
            root_uri,
            root: root.clone(),
            stdin: AsyncMutex::new(stdin),
            child: AsyncMutex::new(Some(child)),
            next_id: AtomicI64::new(1),
            pending: SyncMutex::new(HashMap::new()),
            diagnostics: SyncMutex::new(DiagnosticsCache::default()),
            open_files: SyncMutex::new(HashMap::new()),
            settings,
            capabilities: SyncMutex::new(Value::Null),
            pull_supported: AtomicBool::new(false),
            events,
            in_flight: AtomicUsize::new(0),
            last_used: SyncMutex::new(Instant::now()),
            exited: AtomicBool::new(false),
            shutdown_started: AtomicBool::new(false),
            stopped,
            response_tx: SyncMutex::new(response_tx),
            response_writer: SyncMutex::new(None),
            diag_seq,
            debounce_pending: SyncMutex::new(HashSet::new()),
            debouncing: AtomicBool::new(false),
            stderr: SyncMutex::new(String::new()),
            request_timeout,
            diagnostics_wait,
            pid,
        });

        if let Some(response_rx) = response_rx {
            let handle = tokio::spawn(response_writer_loop(Arc::downgrade(&inner), response_rx));
            *inner.response_writer.lock() = Some(handle);
        }
        let read_task = stdout.map(|stdout| {
            let reader = FrameReader::new(BufReader::new(stdout));
            tokio::spawn(read_loop(Arc::clone(&inner), reader))
        });
        let stderr_task =
            stderr.map(|stderr| tokio::spawn(stderr_loop(Arc::clone(&inner), stderr)));

        let client = Self { inner };
        let mut cleanup = SpawnCleanup {
            client: Some(client.clone()),
            read_task,
            stderr_task,
        };
        let result = client.initialize(&server, init_timeout).await;
        cleanup.disarm();
        match result {
            Ok(()) => Ok(client),
            Err(error) => {
                client.force_kill().await;
                Err(error)
            }
        }
    }
}

struct SpawnCleanup {
    client: Option<LspClient>,
    read_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
}

impl SpawnCleanup {
    fn disarm(&mut self) {
        self.client = None;
        self.read_task = None;
        self.stderr_task = None;
    }
}

impl Drop for SpawnCleanup {
    fn drop(&mut self) {
        if let Some(handle) = self.read_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_task.take() {
            handle.abort();
        }
        if let Some(client) = self.client.take() {
            client.inner.mark_stopped();
            client.inner.response_tx.lock().take();
            if let Some(handle) = client.inner.response_writer.lock().take() {
                handle.abort();
            }
            if let Ok(mut guard) = client.inner.stdin.try_lock() {
                guard.take();
            }
            if let Ok(mut guard) = client.inner.child.try_lock()
                && let Some(child) = guard.as_mut()
            {
                let _ = child.start_kill();
            }
            client.inner.exited.store(true, Ordering::Release);
        }
    }
}

/// Build the configured child command for a language server.
///
/// Bare program names are resolved on `PATH` honoring `PATHEXT`; `.cmd`/`.bat`
/// shims are wrapped in `cmd.exe /D /S /C` on Windows.
fn build_command(
    server: &crate::config::LspServerConfig,
    argv: &[String],
    root: &std::path::Path,
) -> Result<Command, LspError> {
    let Some(program) = argv.first() else {
        return Err(LspError::Unavailable {
            server: server.id.clone(),
            reason: "no command configured".into(),
        });
    };
    let path = explicit_env(&server.env, "PATH").or_else(|| std::env::var_os("PATH"));
    let pathext = explicit_env(&server.env, "PATHEXT")
        .map(|value| value.to_string_lossy().into_owned())
        .or_else(|| std::env::var("PATHEXT").ok());
    let comspec = std::env::var("COMSPEC").ok();
    let plan = crate::command::plan_launch(
        program,
        &argv[1..],
        path.as_deref(),
        pathext.as_deref(),
        comspec.as_deref(),
        cfg!(windows),
    )
    .map_err(|message| LspError::Spawn {
        server: server.id.clone(),
        message,
        missing: false,
    })?;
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
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Tokio kills the direct child on drop; unsafe Job Object code is
        // forbidden by the workspace lints.
        .kill_on_drop(true);
    if !server.env.is_empty() {
        command.envs(server.env.clone());
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(command)
}

/// Reads an environment override from the server environment map. Windows
/// variable names are ASCII case-insensitive.
fn explicit_env(environment: &BTreeMap<String, String>, key: &str) -> Option<OsString> {
    crate::command::find_env(
        environment
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
        key,
        cfg!(windows),
    )
    .map(OsString::from)
}

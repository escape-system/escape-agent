//! Persistent `ripwire <root> [--scip=...] [--exclude=...] --mcp` child:
//! spawn/initialize, JSON-RPC request/response pairing and tool invocation.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::super::ripwire::is_allowed_ripwire_env;
use super::client::{drain_stderr_pipe, spawn_retrying_busy_executable};
use super::wire::{extract_mcp_text, truncate_snippet};
use super::{McpCallError, McpToolOutput};

const MAX_MCP_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_AUTO_EXCLUDES: usize = 16;

const DIRECT_ASSET_DIRS: &[&str] = &[
    "static/assets",
    "web/dist",
    "web/build",
    "ui/dist",
    "public/assets",
    "assets/dist",
];

const WORKSPACE_PARENT_ASSET_DIRS: &[(&str, &[&str])] = &[
    ("crates", &["static/assets", "web/dist", "public/assets"]),
    ("packages", &["dist", "build", "static/assets"]),
    ("apps", &["dist", "build", "static/assets"]),
    ("ui", &["dist", "build", "static/assets"]),
    ("web", &["dist", "build", "static/assets"]),
];

fn is_js_bundle_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("js")
                || ext.eq_ignore_ascii_case("mjs")
                || ext.eq_ignore_ascii_case("cjs")
                || ext.eq_ignore_ascii_case("map")
        })
}

fn dir_contains_js_bundle(dir: &Path, depth_remaining: u8) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_file() && is_js_bundle_file(&path) {
            return true;
        }
        if depth_remaining > 0
            && file_type.is_dir()
            && dir_contains_js_bundle(&path, depth_remaining - 1)
        {
            return true;
        }
    }
    false
}

/// Detect known built/minified web asset directories under `root` that actually
/// exist on disk and contain `.js`/`.mjs`/`.cjs`/`.map` artifacts.
///
/// Small repositories and test fixtures without real JS asset bundles receive an
/// empty list so zero extra `--exclude=` flags are emitted.
pub(in crate::code_map) fn discover_asset_bundle_excludes(root: &Path) -> Vec<String> {
    let mut found = BTreeSet::new();

    for rel in DIRECT_ASSET_DIRS {
        let candidate = root.join(rel);
        if candidate.is_dir() && dir_contains_js_bundle(&candidate, 1) {
            found.insert(format!("{rel}/"));
        }
    }

    for &(parent, suffixes) in WORKSPACE_PARENT_ASSET_DIRS {
        let parent_dir = root.join(parent);
        let Ok(children) = fs::read_dir(&parent_dir) else {
            continue;
        };
        for child in children.flatten() {
            let Ok(ft) = child.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let Some(child_name) = child.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            for suffix in suffixes {
                let candidate = child.path().join(suffix);
                if candidate.is_dir() && dir_contains_js_bundle(&candidate, 1) {
                    found.insert(format!("{parent}/{child_name}/{suffix}/"));
                }
            }
        }
    }

    found.into_iter().take(MAX_AUTO_EXCLUDES).collect()
}

#[derive(Debug)]
pub(super) struct McpDaemon {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr_buf: Arc<StdMutex<Vec<u8>>>,
    stderr_task: JoinHandle<()>,
    next_id: u64,
}

impl Drop for McpDaemon {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        self.stderr_task.abort();
    }
}

impl McpDaemon {
    pub(super) async fn spawn_and_init(
        binary: &Path,
        root: &Path,
        scip_path: Option<&Path>,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        timeout: Duration,
    ) -> Result<Self, McpCallError> {
        let mut cmd = Command::new(binary);
        cmd.arg(root);
        for exclude in discover_asset_bundle_excludes(root) {
            cmd.arg(format!("--exclude={exclude}"));
        }
        if let Some(scip) = scip_path {
            cmd.arg(format!("--scip={}", scip.display()));
        }
        cmd.arg("--mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .kill_on_drop(true);
        for (key, val) in std::env::vars_os() {
            if key.to_str().is_some_and(is_allowed_ripwire_env) {
                cmd.env(key, val);
            }
        }
        #[cfg(windows)]
        crate::util::hide_console_tokio(&mut cmd);

        let mut child = spawn_retrying_busy_executable(&mut cmd, binary, cancel).await?;

        let stdin = child.stdin.take().ok_or_else(|| McpCallError::Io {
            message: "ripwire --mcp missing stdin pipe".to_string(),
            stderr: Vec::new(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| McpCallError::Io {
            message: "ripwire --mcp missing stdout pipe".to_string(),
            stderr: Vec::new(),
        })?;
        let stderr = child.stderr.take().ok_or_else(|| McpCallError::Io {
            message: "ripwire --mcp missing stderr pipe".to_string(),
            stderr: Vec::new(),
        })?;

        let stderr_buf = Arc::new(StdMutex::new(Vec::new()));
        let stderr_buf_clone = Arc::clone(&stderr_buf);
        let stderr_task = tokio::spawn(async move {
            drain_stderr_pipe(stderr, stderr_buf_clone).await;
        });

        let mut daemon = Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr_buf,
            stderr_task,
            next_id: 1,
        };

        daemon.initialize_session(cancel, deadline, timeout).await?;

        // Drain startup diagnostics before serving real tool calls.
        let _ = daemon.take_stderr();
        Ok(daemon)
    }

    async fn initialize_session(
        &mut self,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        timeout: Duration,
    ) -> Result<(), McpCallError> {
        let init_id = self.take_id();
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {
                    "name": "escape-agent",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        });

        if let Err(err) = self.write_json(&init_req).await {
            let stderr = self.take_stderr();
            return Err(match err {
                McpCallError::Io { .. } => McpCallError::CliOnly { stderr },
                other => other,
            });
        }

        match self
            .read_response_for_id(init_id, cancel, deadline, timeout, true, true)
            .await
        {
            Ok(val) if val.get("result").is_some() => {}
            Ok(_) => {
                let stderr = self.take_stderr();
                return Err(McpCallError::CliOnly { stderr });
            }
            Err(err) => return Err(err),
        }

        let initialized_notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        self.write_json(&initialized_notif).await?;

        // Pre-read full legend dictionary once per persistent session so
        // subsequent verb responses omit repeated XML glossary bloat.
        let dict_id = self.take_id();
        let dict_req = json!({
            "jsonrpc": "2.0",
            "id": dict_id,
            "method": "resources/read",
            "params": {
                "uri": "ripwire://legend-dict/full"
            }
        });
        self.write_json(&dict_req).await?;
        let _ = self
            .read_response_for_id(dict_id, cancel, deadline, timeout, true, false)
            .await?;

        Ok(())
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn take_stderr(&self) -> Vec<u8> {
        let mut guard = self
            .stderr_buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    async fn write_json(&mut self, msg: &Value) -> Result<(), McpCallError> {
        let mut line = serde_json::to_vec(msg).map_err(|err| McpCallError::Io {
            message: format!("failed to serialize MCP request: {err}"),
            stderr: self.take_stderr(),
        })?;
        line.push(b'\n');
        self.stdin
            .write_all(&line)
            .await
            .map_err(|err| McpCallError::Io {
                message: format!("failed writing to ripwire --mcp stdin: {err}"),
                stderr: self.take_stderr(),
            })?;
        self.stdin.flush().await.map_err(|err| McpCallError::Io {
            message: format!("failed flushing ripwire --mcp stdin: {err}"),
            stderr: self.take_stderr(),
        })?;
        Ok(())
    }

    async fn read_bounded_line(&mut self, buf: &mut Vec<u8>) -> std::io::Result<usize> {
        buf.clear();
        loop {
            let available = self.stdout.fill_buf().await?;
            if available.is_empty() {
                return Ok(buf.len());
            }
            if let Some(nl) = available.iter().position(|b| *b == b'\n') {
                let take = nl + 1;
                if buf.len().saturating_add(take) > MAX_MCP_LINE_BYTES {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "ripwire --mcp response line exceeded 16 MiB limit",
                    ));
                }
                buf.extend_from_slice(&available[..take]);
                self.stdout.consume(take);
                return Ok(buf.len());
            }
            let len = available.len();
            if buf.len().saturating_add(len) > MAX_MCP_LINE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "ripwire --mcp response line exceeded 16 MiB limit",
                ));
            }
            buf.extend_from_slice(available);
            self.stdout.consume(len);
        }
    }

    async fn read_response_for_id(
        &mut self,
        expected_id: u64,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        timeout: Duration,
        cold: bool,
        allow_cli_fallback_on_non_json: bool,
    ) -> Result<Value, McpCallError> {
        let mut raw_line = Vec::new();
        loop {
            let read_res = tokio::select! {
                () = cancel.cancelled() => {
                    return Err(McpCallError::Cancelled);
                }
                () = tokio::time::sleep_until(deadline) => {
                    return Err(McpCallError::Timeout { timeout, cold });
                }
                res = self.read_bounded_line(&mut raw_line) => res,
            };

            let bytes_read = match read_res {
                Ok(n) => n,
                Err(err) => {
                    let stderr = self.take_stderr();
                    return Err(if allow_cli_fallback_on_non_json {
                        McpCallError::CliOnly { stderr }
                    } else {
                        McpCallError::Io {
                            message: format!("failed reading ripwire --mcp stdout: {err}"),
                            stderr,
                        }
                    });
                }
            };

            if bytes_read == 0 {
                // Brief grace yield lets the stderr reader finish flushing.
                tokio::task::yield_now().await;
                let stderr = self.take_stderr();
                return Err(if allow_cli_fallback_on_non_json {
                    McpCallError::CliOnly { stderr }
                } else {
                    McpCallError::Io {
                        message: "ripwire --mcp closed stdout unexpectedly".to_string(),
                        stderr,
                    }
                });
            }

            let line = String::from_utf8_lossy(&raw_line);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
                let stderr = self.take_stderr();
                return Err(if allow_cli_fallback_on_non_json {
                    McpCallError::CliOnly { stderr }
                } else {
                    McpCallError::Io {
                        message: format!(
                            "invalid JSON-RPC line from ripwire --mcp: {}",
                            truncate_snippet(trimmed, 120)
                        ),
                        stderr,
                    }
                });
            };

            let Some(msg_id) = parsed.get("id").and_then(Value::as_u64) else {
                // Skip server notifications that carry no request id.
                continue;
            };
            if msg_id == expected_id {
                return Ok(parsed);
            }
        }
    }

    pub(super) async fn call_tool(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
        timeout: Duration,
        cold: bool,
    ) -> Result<McpToolOutput, McpCallError> {
        let req_id = self.take_id();
        let req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        });
        self.write_json(&req).await?;
        let resp = self
            .read_response_for_id(req_id, cancel, deadline, timeout, cold, false)
            .await?;
        let stderr = self.take_stderr();

        if let Some(err_obj) = resp.get("error") {
            let message = err_obj
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| err_obj.to_string(), ToString::to_string);
            return Err(McpCallError::Tool { message, stderr });
        }

        let Some(result) = resp.get("result") else {
            return Err(McpCallError::Io {
                message: "ripwire --mcp response missing result field".to_string(),
                stderr,
            });
        };

        let text = extract_mcp_text(result);
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(McpCallError::Tool {
                message: if text.is_empty() {
                    "ripwire --mcp reported an error".to_string()
                } else {
                    text
                },
                stderr,
            });
        }

        Ok(McpToolOutput { text, stderr })
    }
}

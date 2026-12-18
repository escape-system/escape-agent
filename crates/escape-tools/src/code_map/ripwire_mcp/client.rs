use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use super::daemon::McpDaemon;
use super::pool::{acquire_slot, mark_cli_only};
use super::{McpCallError, McpToolOutput};

/// Maximum stderr bytes buffered per daemon before oldest content is discarded.
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Spawns the MCP child, retrying a transient `ETXTBSY`.
///
/// `execve` fails with `ETXTBSY` ("Text file busy") while any process still
/// holds the target open for writing. That is not a hypothetical: `ripwire` is
/// rebuilt by the release/test pipeline, and a freshly written or freshly
/// copied executable can be briefly undroppable while the writer's descriptor
/// is open. It is also reproducible under load in this workspace's own test
/// suite (observed as `failed to spawn … --mcp: Text file busy (os error 26)`
/// in 3 of 40 runs).
///
/// The condition is momentary, so retrying briefly is the correct response; a
/// binary that is *genuinely* not runnable fails fast with a different errno
/// (`EACCES`, `ENOEXEC`, `ENOENT`) and is surfaced unchanged as `Io`, exactly as
/// before. A deadlock is impossible: the loop is bounded and cancellation is
/// honoured on every iteration.
pub(super) async fn spawn_retrying_busy_executable(
    cmd: &mut Command,
    binary: &Path,
    cancel: &CancellationToken,
) -> Result<Child, McpCallError> {
    /// Total attempts for a busy executable, including the first.
    const BUSY_EXEC_ATTEMPTS: u32 = 40;
    /// Backoff between `ETXTBSY` attempts. Short enough that a healthy spawn is
    /// imperceptibly delayed, long enough for a finishing writer to close.
    const BUSY_EXEC_BACKOFF: Duration = Duration::from_millis(5);

    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(err)
                if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < BUSY_EXEC_ATTEMPTS =>
            {
                tokio::select! {
                    () = cancel.cancelled() => return Err(McpCallError::Cancelled),
                    () = tokio::time::sleep(BUSY_EXEC_BACKOFF) => {}
                }
            }
            Err(err) => {
                return Err(McpCallError::Io {
                    message: format!("failed to spawn {} --mcp: {err}", binary.display()),
                    stderr: Vec::new(),
                });
            }
        }
    }
}

pub(super) async fn drain_stderr_pipe(
    mut pipe: tokio::process::ChildStderr,
    buf: Arc<StdMutex<Vec<u8>>>,
) {
    let mut chunk = [0_u8; 4096];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut guard = buf
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let available = MAX_STDERR_BYTES.saturating_sub(guard.len());
                if n > available {
                    let drop_count = n.saturating_sub(available).min(guard.len());
                    guard.drain(..drop_count);
                }
                let start = n.saturating_sub(MAX_STDERR_BYTES);
                guard.extend_from_slice(&chunk[start..n]);
            }
        }
    }
}

/// Execute an MCP tool call on a persistent `ripwire <root> --mcp` daemon.
#[cfg(all(test, unix))]
pub(in crate::code_map) async fn call_mcp_tool(
    binary: &Path,
    root: &Path,
    cancel: &CancellationToken,
    timeout: Duration,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpToolOutput, McpCallError> {
    call_mcp_tool_with_scip(binary, root, None, cancel, timeout, tool_name, arguments).await
}

/// Execute an MCP tool call on a persistent `ripwire <root> [--scip=...] --mcp` daemon.
pub(crate) async fn call_mcp_tool_with_scip(
    binary: &Path,
    root: &Path,
    scip_path: Option<&Path>,
    cancel: &CancellationToken,
    timeout: Duration,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpToolOutput, McpCallError> {
    let (fingerprint, slot) = match acquire_slot(binary, root, scip_path) {
        Ok(pair) => pair,
        Err(stderr) => return Err(McpCallError::CliOnly { stderr }),
    };

    let mut guard = tokio::select! {
        () = cancel.cancelled() => return Err(McpCallError::Cancelled),
        g = slot.daemon.lock() => g,
    };

    let was_already_warm = guard.is_some();
    if guard.is_none() {
        match McpDaemon::spawn_and_init(binary, root, scip_path, cancel, timeout).await {
            Ok(daemon) => {
                *guard = Some(daemon);
            }
            Err(McpCallError::CliOnly { stderr }) => {
                mark_cli_only(fingerprint, root, scip_path);
                return Err(McpCallError::CliOnly { stderr });
            }
            Err(err) => return Err(err),
        }
    }

    let first_attempt = guard
        .as_mut()
        .expect("daemon initialized")
        .call_tool(tool_name, arguments, cancel, timeout)
        .await;

    match first_attempt {
        Ok(out) => {
            slot.touch();
            Ok(out)
        }
        Err(err @ (McpCallError::Timeout { .. } | McpCallError::Cancelled)) => {
            // Drop and kill daemon on timeout or cancel so pipe never desyncs.
            guard.take();
            Err(err)
        }
        Err(McpCallError::Io { .. }) if was_already_warm => {
            // Broken pipe / restarted child: respawn once transparently.
            guard.take();
            let mut fresh =
                match McpDaemon::spawn_and_init(binary, root, scip_path, cancel, timeout).await {
                    Ok(daemon) => daemon,
                    Err(McpCallError::CliOnly { stderr }) => {
                        mark_cli_only(fingerprint, root, scip_path);
                        return Err(McpCallError::CliOnly { stderr });
                    }
                    Err(err) => return Err(err),
                };
            let retry_res = fresh.call_tool(tool_name, arguments, cancel, timeout).await;
            match retry_res {
                Ok(out) => {
                    *guard = Some(fresh);
                    slot.touch();
                    Ok(out)
                }
                Err(err) => {
                    if matches!(err, McpCallError::Timeout { .. } | McpCallError::Cancelled) {
                        drop(fresh);
                    } else {
                        *guard = Some(fresh);
                    }
                    Err(err)
                }
            }
        }
        Err(err) => {
            if matches!(err, McpCallError::Io { .. }) {
                guard.take();
            } else {
                slot.touch();
            }
            Err(err)
        }
    }
}

use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use super::super::ripwire::configured_ripwire_cold_timeout;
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

/// Execute an MCP tool call on a persistent `ripwire <root> --mcp` daemon
/// using a strict explicit timeout for both cold start and warm calls (tests).
#[cfg(all(test, unix))]
pub(in crate::code_map) async fn call_mcp_tool(
    binary: &Path,
    root: &Path,
    cancel: &CancellationToken,
    timeout: Duration,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpToolOutput, McpCallError> {
    call_mcp_tool_with_timeouts(
        binary, root, None, cancel, timeout, timeout, tool_name, arguments,
    )
    .await
}

/// Execute an MCP tool call on a persistent `ripwire <root> [--scip=...] --mcp` daemon.
///
/// Cold starts (daemon spawn + initial full-repo parse + first RPC) use
/// [`configured_ripwire_cold_timeout`], while warm daemon calls use `timeout`.
pub(crate) async fn call_mcp_tool_with_scip(
    binary: &Path,
    root: &Path,
    scip_path: Option<&Path>,
    cancel: &CancellationToken,
    timeout: Duration,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpToolOutput, McpCallError> {
    let cold_timeout = configured_ripwire_cold_timeout().max(timeout);
    call_mcp_tool_with_timeouts(
        binary,
        root,
        scip_path,
        cancel,
        timeout,
        cold_timeout,
        tool_name,
        arguments,
    )
    .await
}

/// Execute an MCP tool call with explicit `warm_timeout` (already-warm daemon)
/// and `cold_timeout` (initial spawn + full-repo parse + first RPC).
///
/// Waiting on `slot.daemon.lock()` is cancellation-aware and bounded separately
/// from the per-RPC deadline, so concurrent callers queuing behind an active
/// query never eat into their own RPC deadline and never kill a live daemon.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn call_mcp_tool_with_timeouts(
    binary: &Path,
    root: &Path,
    scip_path: Option<&Path>,
    cancel: &CancellationToken,
    warm_timeout: Duration,
    cold_timeout: Duration,
    tool_name: &str,
    arguments: &Value,
) -> Result<McpToolOutput, McpCallError> {
    let (fingerprint, slot) = match acquire_slot(binary, root, scip_path) {
        Ok(pair) => pair,
        Err(stderr) => return Err(McpCallError::CliOnly { stderr }),
    };

    // Wait for the per-root daemon lock without charging queue wait against
    // the RPC timeout and without touching or killing the live daemon if the
    // queue wait itself times out.
    let lock_wait_budget = cold_timeout.max(warm_timeout).saturating_add(warm_timeout);
    let mut guard = tokio::select! {
        () = cancel.cancelled() => return Err(McpCallError::Cancelled),
        () = tokio::time::sleep(lock_wait_budget) => {
            return Err(McpCallError::Timeout {
                timeout: lock_wait_budget,
                cold: false,
            });
        }
        g = slot.daemon.lock() => g,
    };

    let was_already_warm = guard.is_some();
    let (effective_timeout, rpc_deadline, is_cold) = if was_already_warm {
        (
            warm_timeout,
            tokio::time::Instant::now() + warm_timeout,
            false,
        )
    } else {
        let cold_deadline = tokio::time::Instant::now() + cold_timeout;
        match McpDaemon::spawn_and_init(
            binary,
            root,
            scip_path,
            cancel,
            cold_deadline,
            cold_timeout,
        )
        .await
        {
            Ok(daemon) => {
                *guard = Some(daemon);
            }
            Err(McpCallError::CliOnly { stderr }) => {
                mark_cli_only(fingerprint, root, scip_path);
                return Err(McpCallError::CliOnly { stderr });
            }
            Err(err) => return Err(err),
        }
        (cold_timeout, cold_deadline, true)
    };

    let first_attempt = guard
        .as_mut()
        .expect("daemon initialized")
        .call_tool(
            tool_name,
            arguments,
            cancel,
            rpc_deadline,
            effective_timeout,
            is_cold,
        )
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
            // Broken pipe / restarted child: respawn once transparently using
            // the cold-start budget since the fresh child must re-index.
            guard.take();
            let respawn_deadline = tokio::time::Instant::now() + cold_timeout;
            let mut fresh = match McpDaemon::spawn_and_init(
                binary,
                root,
                scip_path,
                cancel,
                respawn_deadline,
                cold_timeout,
            )
            .await
            {
                Ok(daemon) => daemon,
                Err(McpCallError::CliOnly { stderr }) => {
                    mark_cli_only(fingerprint, root, scip_path);
                    return Err(McpCallError::CliOnly { stderr });
                }
                Err(err) => return Err(err),
            };
            let retry_res = fresh
                .call_tool(
                    tool_name,
                    arguments,
                    cancel,
                    respawn_deadline,
                    cold_timeout,
                    true,
                )
                .await;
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

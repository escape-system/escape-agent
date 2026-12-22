//! `shell` tool: foreground command execution with bounded head/tail capture and spill slots.

mod capture;
mod process;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::sandbox::{ShellSandboxMode, build_sandboxed_shell_command};
use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};
use capture::{
    CaptureBuffer, DEFAULT_CAPTURE_LIMIT_BYTES, OUTPUT_DRAIN_TIMEOUT, drain_output_task,
    max_segment_bytes, preview_output, save_spill_slot, spawn_stream_collector,
};
#[cfg(unix)]
use process::{ProcessGroupGuard, signal_name};
use process::{check_cmd_newlines, kill_tree, select_shell};

pub use capture::{
    MAX_SEGMENT_BYTES, MIN_CAPTURE_LIMIT_BYTES, OUTPUT_PREVIEW_BYTES, OUTPUT_SLOTS,
    RECORD_OVERHEAD_BYTES,
};

pub const DEFAULT_TIMEOUT_MS: u64 = 2 * 60 * 1_000;
pub const MAX_LINES: usize = 2_000;
pub const MAX_BYTES: usize = 50 * 1024;

/// Per-call runtime overrides for [`ShellTool`] (session `metadata.environment`,
/// `tool_output` bounds, and OS sandbox settings).
#[derive(Debug, Clone, Default)]
pub struct ShellRunConfig {
    pub env: BTreeMap<String, String>,
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
    pub sandbox: ShellSandboxMode,
    pub writable_paths: Vec<PathBuf>,
    pub scrub_secrets: bool,
}

tokio::task_local! {
    static SHELL_RUN_CONFIG: ShellRunConfig;
}

/// Bind session environment variables and `tool_output` bounds for one [`ShellTool`] execution.
pub async fn with_shell_config<F, T>(config: ShellRunConfig, fut: F) -> T
where
    F: Future<Output = T>,
{
    SHELL_RUN_CONFIG.scope(config, fut).await
}

fn current_shell_config() -> ShellRunConfig {
    SHELL_RUN_CONFIG.try_with(Clone::clone).unwrap_or_default()
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ShellTool;

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        "Execute a shell command and return its output. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. When output is large, the full result is saved to a file and a truncated preview is returned. Rely on automatic truncation unless filtering the output is more useful. Commands accept an optional timeout; a timeout of 0 disables it."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command string to execute"
                },
                "workdir": {
                    "type": "string",
                    "description": "Working directory to execute the command in. Defaults to the current working directory. When possible, avoid changing directories in the command and set the working directory here instead."
                },
                "timeout": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Timeout in milliseconds. Set to 0 to disable the timeout. Defaults to 120000 for foreground commands."
                },
                "background": {
                    "type": "boolean",
                    "description": "Run the command in the background and return immediately (useful for dev servers and long-running builds). Background execution is not available in phase 1."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)] // Foreground execution, capture and presentation are one flow.
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let command = util::required_string(&input, "command")?;
        let workdir_input = util::optional_string(&input, "workdir")?;
        let timeout_ms = util::optional_u64(&input, "timeout")?.unwrap_or(DEFAULT_TIMEOUT_MS);
        let background = util::optional_bool(&input, "background")?.unwrap_or(false);

        if background {
            return Err(ToolError::new(
                "Background shell execution is not supported in phase 1; run the command in the foreground or start a service.",
            ));
        }

        if let Err(reason) = crate::shell_guard::check_shell_command(&command) {
            return Err(ToolError::new(reason));
        }

        if ctx
            .cancel
            .as_ref()
            .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
        {
            return Err(ToolError::new("Tool execution cancelled"));
        }

        let workdir = match workdir_input {
            Some(value) => util::resolve_from(&ctx.cwd, &value),
            None => ctx.cwd.clone(),
        };
        let workdir_check = workdir.clone();
        tokio::task::spawn_blocking(move || match fs::metadata(&workdir_check) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Ok(_) => Err(ToolError::new(format!(
                "Working directory is not a directory: {}",
                workdir_check.display()
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(ToolError::new(format!(
                "Working directory does not exist: {}",
                workdir_check.display()
            ))),
            Err(error) => Err(ToolError::new(format!(
                "Unable to access working directory {}: {error}",
                workdir_check.display()
            ))),
        })
        .await
        .map_err(|e| ToolError::new(format!("Workdir check failed: {e}")))??;

        let (shell, kind) = select_shell();
        check_cmd_newlines(kind, &command).map_err(ToolError::new)?;
        let shell_id = format!("sh_{:012x}", util::unique() & 0xffff_ffff_ffff);

        // Without pipefail a pipeline reports the *last* segment's status, so
        // `cargo clippy … | tail` looks like a success even when clippy failed.
        // pipefail makes the pipeline report the last non-zero status, which is
        // the status a reader expects; a POSIX sh without pipefail support keeps
        // the historical last-segment behaviour rather than refusing to run.
        let shell_args = process::shell_args_for(kind, &shell);
        let run_cfg = current_shell_config();
        let (mut process, sandboxed) = build_sandboxed_shell_command(
            &shell,
            shell_args,
            &command,
            &workdir,
            run_cfg.sandbox,
            &run_cfg.writable_paths,
            run_cfg.scrub_secrets,
        )
        .map_err(ToolError::new)?;
        let sandbox_fallback = run_cfg.sandbox == ShellSandboxMode::Auto && !sandboxed;
        process
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in &run_cfg.env {
            process.env(key, value);
        }
        process
            .env("TERM", "xterm-256color")
            .env("ESCAPE_TERMINAL", "1")
            .env("ESCAPE_AGENT", "1")
            .env("AGENT", "1")
            .env("ESCAPE_SESSION_ID", &ctx.session_id)
            .kill_on_drop(true);
        if std::env::var_os("AI_AGENT").is_none() {
            process.env("AI_AGENT", "escape-agent");
        }
        #[cfg(unix)]
        process.process_group(0);
        #[cfg(windows)]
        util::hide_console_tokio(&mut process);

        let mut child = process.spawn().map_err(|error| {
            ToolError::new(format!("Unable to execute command: {command}: {error}"))
        })?;
        let pid = child.id().unwrap_or(0);
        #[cfg(unix)]
        let mut pg_guard = ProcessGroupGuard { pid };

        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::new("Unable to capture shell stdout"))?;
        let child_stderr = child
            .stderr
            .take()
            .ok_or_else(|| ToolError::new("Unable to capture shell stderr"))?;
        let capture = Arc::new(Mutex::new(CaptureBuffer::new(DEFAULT_CAPTURE_LIMIT_BYTES)));
        let cancel = ctx.cancel.clone().unwrap_or_default();
        let output_task = spawn_stream_collector(
            child_stdout,
            child_stderr,
            Arc::clone(&capture),
            max_segment_bytes(DEFAULT_CAPTURE_LIMIT_BYTES),
            cancel.clone(),
        );

        let mut timed_out = false;
        let status = if timeout_ms == 0 {
            tokio::select! {
                () = cancel.cancelled() => {
                    let _ = kill_tree(&mut child, pid).await;
                    #[cfg(unix)]
                    pg_guard.defuse();
                    output_task.abort();
                    return Err(ToolError::new("Tool execution cancelled"));
                }
                res = child.wait() => res.map_err(|error| {
                    ToolError::new(format!("Unable to execute command: {command}: {error}"))
                })?,
            }
        } else {
            tokio::select! {
                () = cancel.cancelled() => {
                    let _ = kill_tree(&mut child, pid).await;
                    #[cfg(unix)]
                    pg_guard.defuse();
                    output_task.abort();
                    return Err(ToolError::new("Tool execution cancelled"));
                }
                res = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()) => {
                    match res {
                        Ok(Ok(status)) => status,
                        Ok(Err(error)) => {
                            output_task.abort();
                            return Err(ToolError::new(format!(
                                "Unable to execute command: {command}: {error}"
                            )));
                        }
                        Err(_) => {
                            timed_out = true;
                            kill_tree(&mut child, pid).await.map_err(|error| {
                                output_task.abort();
                                ToolError::new(format!("Unable to terminate timed out command: {error}"))
                            })?
                        }
                    }
                }
            }
        };
        #[cfg(unix)]
        pg_guard.reap_async().await;

        let (output_truncated, output_collection_error) =
            drain_output_task(output_task, OUTPUT_DRAIN_TIMEOUT).await;
        let snapshot = capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_snapshot();

        let output_to_save = snapshot.interleaved.clone();
        let output_path = tokio::task::spawn_blocking(move || save_spill_slot(&output_to_save))
            .await
            .map_err(|error| ToolError::new(format!("Unable to save shell output: {error}")))?
            .map_err(|error| ToolError::new(format!("Unable to save shell output: {error}")))?;

        let max_lines = run_cfg.max_lines.filter(|v| *v > 0).unwrap_or(MAX_LINES);
        let max_bytes = run_cfg.max_bytes.filter(|v| *v > 0).unwrap_or(MAX_BYTES);
        let (text, truncated, total, shown) =
            preview_output(&snapshot.interleaved, max_lines, max_bytes);

        let exit = status.code();
        #[cfg(unix)]
        let signal = if timed_out {
            None
        } else {
            use std::os::unix::process::ExitStatusExt;
            status.signal().map(signal_name)
        };
        #[cfg(not(unix))]
        let signal: Option<&'static str> = None;

        let mut body = if text.is_empty() {
            "(no output)".to_string()
        } else {
            text
        };
        let capture_dropped = snapshot.dropped_total();
        if truncated {
            let first = total.saturating_sub(shown) + 1;
            let _ = write!(
                body,
                "\n\n[showing lines {first}-{total} of {total}; full output saved to {}]",
                output_path.display()
            );
        }
        if capture_dropped > 0 {
            let _ = write!(
                body,
                "\n\n[Capture limit: {capture_dropped} bytes of output were not captured. The beginning and end of the output are preserved.]"
            );
        }
        if output_truncated {
            body.push_str(
                "\n\n[Output may be incomplete because stream draining timed out after process exit.]",
            );
        }
        if let Some(error) = &output_collection_error {
            let _ = write!(body, "\n\n[Output collection error: {error}]");
        }

        let mut parts = vec![body];
        if timed_out {
            parts.push(format!(
                "Command exceeded timeout of {timeout_ms} ms. Retry with a larger timeout if the command is expected to take longer."
            ));
        } else if let Some(signal) = signal {
            parts.push(format!("Killed by {signal}"));
        } else if let Some(code) = exit
            && code != 0
        {
            parts.push(format!("Exited with code {code}"));
        }

        let mut metadata = json!({
            "status": if timed_out { "timeout" } else { "completed" },
            "truncated": truncated || capture_dropped > 0 || output_truncated,
            "sandboxed": sandboxed,
            "shellID": shell_id,
            "outputPath": output_path.display().to_string(),
            "stdoutBytes": snapshot.stdout_bytes,
            "stderrBytes": snapshot.stderr_bytes,
        });
        if let Some(object) = metadata.as_object_mut() {
            if sandbox_fallback {
                object.insert("sandboxFallback".to_string(), json!(true));
            }
            if capture_dropped > 0 {
                object.insert("captureDroppedBytes".to_string(), json!(capture_dropped));
                object.insert(
                    "captureDroppedStdoutBytes".to_string(),
                    json!(snapshot.dropped_stdout_bytes),
                );
                object.insert(
                    "captureDroppedStderrBytes".to_string(),
                    json!(snapshot.dropped_stderr_bytes),
                );
            }
            if output_truncated {
                object.insert("outputTruncated".to_string(), json!(true));
            }
            if !snapshot.stderr.is_empty() {
                let (stderr_preview, _, _, _) =
                    preview_output(&snapshot.stderr, max_lines, max_bytes);
                object.insert("stderrPreview".to_string(), json!(stderr_preview));
            }
            if !timed_out {
                if let Some(code) = exit {
                    object.insert("exit".to_string(), json!(code));
                }
                if let Some(signal) = signal {
                    object.insert("signal".to_string(), json!(signal));
                }
            }
            if timed_out {
                object.insert("timeout".to_string(), json!(true));
            }
        }

        Ok(ToolResult::new(
            Some(parts.join("\n\n")),
            None,
            Some(metadata),
        ))
    }
}

//! Interactive PTY-backed official vendor CLI login runner with isolated
//! profile env, real `env_remove` hygiene, throttled sanitized terminal
//! snapshots, and declarative URL/device-code parsing. Never scrapes tokens.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use escape_pty::{CreatePty, PtyConfig, PtyEvent, PtyManager};
use escape_types::{
    ExternalAgentAuthFlowState, ExternalAgentAuthFlowStatus, ExternalAgentDescriptor,
};
use tokio_util::sync::CancellationToken;

use crate::acp::discovery::which;
use crate::acp::error::{AcpError, Result};

use super::parser::{
    declarative_login_invocation, extract_device_code, extract_https_url, sanitize_cli_line,
};
use super::profiles::{isolated_env, now_epoch_ms};

const AUTH_TIMEOUT: Duration = Duration::from_secs(600);
const SNAPSHOT_ROWS: usize = 24;
const SNAPSHOT_MIN_INTERVAL: Duration = Duration::from_millis(120);
const PTY_COLS: u16 = 100;
const PTY_ROWS: u16 = 32;
const STRIPPED_API_KEYS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
];

#[derive(Debug, Clone)]
pub(super) struct LoginInvocation {
    pub(super) binary_candidates: Vec<String>,
    pub(super) args: Vec<String>,
}

/// Handle to write user keystrokes to an active login PTY.
#[derive(Clone)]
pub(super) struct ActiveLoginPty {
    manager: Arc<PtyManager>,
    id: String,
}

impl ActiveLoginPty {
    pub(super) fn write_input(&self, data: &str) -> Result<()> {
        self.manager
            .write(&self.id, data.as_bytes())
            .map_err(|err| AcpError::Io(std::io::Error::other(err.to_string())))
    }

    pub(super) fn terminate(&self) {
        let _ = self.manager.terminate(&self.id);
    }
}

/// Builds a shared `PtyManager` scoped to external-agent login sessions.
pub(super) fn new_login_pty_manager() -> Arc<PtyManager> {
    Arc::new(PtyManager::new(PtyConfig {
        max_live: 16,
        retained_exited: 4,
        buffer_bytes: 128 * 1024,
        read_rows_default: SNAPSHOT_ROWS,
    }))
}

/// Builds the official login invocation from declarative descriptor metadata.
pub(super) fn login_invocation(
    descriptor: &ExternalAgentDescriptor,
    device_code: bool,
) -> Option<LoginInvocation> {
    let (binary_candidates, args) = declarative_login_invocation(descriptor, device_code)?;
    Some(LoginInvocation {
        binary_candidates,
        args,
    })
}

pub(super) fn resolve_login_binary(
    managed_bin_dir: Option<&Path>,
    candidates: &[String],
) -> Option<PathBuf> {
    if let Some(dir) = managed_bin_dir {
        for name in candidates {
            for ext in bin_extensions() {
                let path = dir.join(format!("{name}{ext}"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    candidates.iter().find_map(|name| which(name))
}

fn bin_extensions() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &[".exe", ".cmd", ".bat", ""]
    }
    #[cfg(not(windows))]
    {
        &[""]
    }
}

/// Spawns the official vendor CLI login inside an isolated pseudo-terminal,
/// removing inherited API keys so subscription login flows behave honestly.
pub(super) fn spawn_login_pty(
    pty_manager: &Arc<PtyManager>,
    binary: &Path,
    args: Vec<String>,
    profile_dir: &Path,
    title: &str,
) -> Result<(ActiveLoginPty, tokio::sync::broadcast::Receiver<PtyEvent>)> {
    let mut env = BTreeMap::new();
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env.insert("BROWSER".to_owned(), "true".to_owned());
    for (k, v) in isolated_env(profile_dir)? {
        env.insert(k, v);
    }
    let rx = pty_manager.subscribe();
    let info = pty_manager
        .create(CreatePty {
            id: None,
            shell: Some(binary.to_string_lossy().into_owned()),
            args,
            cwd: profile_dir.to_path_buf(),
            location: None,
            env,
            env_remove: STRIPPED_API_KEYS.iter().map(|s| (*s).to_owned()).collect(),
            cols: PTY_COLS,
            rows: PTY_ROWS,
            title: Some(title.to_owned()),
        })
        .map_err(|err| AcpError::Io(std::io::Error::other(err.to_string())))?;
    Ok((
        ActiveLoginPty {
            manager: Arc::clone(pty_manager),
            id: info.id,
        },
        rx,
    ))
}

/// Monitors a running login PTY with throttled snapshot reads to avoid CPU
/// thrashing during heavy terminal redraws; always flushes on exit.
pub(super) async fn monitor_login_pty<F>(
    handle: ActiveLoginPty,
    mut rx: tokio::sync::broadcast::Receiver<PtyEvent>,
    profile_id: String,
    cancel: CancellationToken,
    mut on_update: F,
) -> Result<ExternalAgentAuthFlowState>
where
    F: FnMut(ExternalAgentAuthFlowState) + Send,
{
    let started_at = now_epoch_ms();
    let mut state = ExternalAgentAuthFlowState {
        status: ExternalAgentAuthFlowStatus::Pending,
        profile_id: Some(profile_id),
        auth_url: None,
        user_code: None,
        interactive: true,
        output_lines: Vec::new(),
        message: Some("Waiting for sign-in…".to_owned()),
        error: None,
        started_at: Some(started_at),
        updated_at: Some(started_at),
    };
    on_update(state.clone());

    let mut last_line: Option<String> = None;
    let mut last_snapshot_at = tokio::time::Instant::now()
        .checked_sub(SNAPSHOT_MIN_INTERVAL)
        .unwrap_or_else(tokio::time::Instant::now);
    let mut dirty = false;
    let deadline = tokio::time::Instant::now() + AUTH_TIMEOUT;
    let mut tick = tokio::time::interval(Duration::from_millis(200));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let exit_code: Option<i32> = loop {
        tokio::select! {
            () = cancel.cancelled() => {
                handle.terminate();
                let _ = handle.manager.remove(&handle.id);
                state.status = ExternalAgentAuthFlowStatus::Cancelled;
                state.interactive = false;
                state.output_lines.clear();
                state.message = Some("Sign-in cancelled.".to_owned());
                state.updated_at = Some(now_epoch_ms());
                on_update(state.clone());
                return Ok(state);
            }
            () = tokio::time::sleep_until(deadline) => {
                handle.terminate();
                let _ = handle.manager.remove(&handle.id);
                state.status = ExternalAgentAuthFlowStatus::Failed;
                state.interactive = false;
                state.error = Some("Sign-in timed out. Try again or run the login command in a terminal.".to_owned());
                state.updated_at = Some(now_epoch_ms());
                on_update(state.clone());
                return Ok(state);
            }
            _ = tick.tick() => {
                if dirty && refresh_snapshot(&handle, &mut state, &mut last_line) {
                    dirty = false;
                    last_snapshot_at = tokio::time::Instant::now();
                    state.updated_at = Some(now_epoch_ms());
                    on_update(state.clone());
                }
            }
            ev = rx.recv() => {
                match ev {
                    Ok(PtyEvent::Output { id, .. }) if id == handle.id => {
                        if last_snapshot_at.elapsed() >= SNAPSHOT_MIN_INTERVAL {
                            dirty = false;
                            last_snapshot_at = tokio::time::Instant::now();
                            if refresh_snapshot(&handle, &mut state, &mut last_line) {
                                state.updated_at = Some(now_epoch_ms());
                                on_update(state.clone());
                            }
                        } else {
                            dirty = true;
                        }
                    }
                    Ok(PtyEvent::Exited { id, exit }) if id == handle.id => {
                        let _ = refresh_snapshot(&handle, &mut state, &mut last_line);
                        break exit;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break None,
                    _ => {}
                }
            }
        }
    };

    let _ = handle.manager.remove(&handle.id);
    state.interactive = false;
    match exit_code {
        Some(0) => {
            state.status = ExternalAgentAuthFlowStatus::Succeeded;
            state.error = None;
            state.output_lines.clear();
            state.message = Some("Signed in via official CLI.".to_owned());
        }
        Some(code) => {
            let detail = last_line.unwrap_or_else(|| format!("exited with code {code}"));
            state.status = ExternalAgentAuthFlowStatus::Failed;
            state.error = Some(detail);
            state.message = None;
        }
        None => {
            let detail =
                last_line.unwrap_or_else(|| "sign-in process ended unexpectedly".to_owned());
            state.status = ExternalAgentAuthFlowStatus::Failed;
            state.error = Some(detail);
            state.message = None;
        }
    }
    state.updated_at = Some(now_epoch_ms());
    on_update(state.clone());
    Ok(state)
}

fn refresh_snapshot(
    handle: &ActiveLoginPty,
    state: &mut ExternalAgentAuthFlowState,
    last_line: &mut Option<String>,
) -> bool {
    let Ok(raw) = handle.manager.snapshot(&handle.id, SNAPSHOT_ROWS) else {
        return false;
    };
    let lines: Vec<String> = raw
        .lines()
        .map(sanitize_cli_line)
        .filter(|l| !l.is_empty())
        .collect();
    let mut changed = false;
    for line in &lines {
        *last_line = Some(line.clone());
        if state.auth_url.is_none()
            && let Some(url) = extract_https_url(line)
        {
            state.auth_url = Some(url);
            state.message = Some("Open the sign-in page to finish authenticating.".to_owned());
            changed = true;
        }
        if state.user_code.is_none()
            && let Some(code) = extract_device_code(line)
        {
            state.user_code = Some(code);
            changed = true;
        }
    }
    if lines != state.output_lines {
        state.output_lines = lines;
        changed = true;
    }
    changed
}

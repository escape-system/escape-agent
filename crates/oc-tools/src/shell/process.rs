#[allow(unused_imports)]
use std::fs::{self, File};
#[allow(unused_imports)]
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use tokio::process::Child;
#[cfg(windows)]
use tokio::process::Command;

#[cfg(unix)]
const KILL_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShellKind {
    Posix,
    #[cfg(windows)]
    PowerShell,
    #[cfg(windows)]
    Cmd,
}

pub(super) fn capture_tail(
    path: &Path,
    max_lines: usize,
    max_bytes: usize,
) -> io::Result<(String, bool, usize, usize)> {
    let mut file = File::open(path)?;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut total_bytes: u64 = 0;
    let mut newlines: usize = 0;
    let mut last_byte: Option<u8> = None;
    let window_cap = max_bytes.saturating_add(4);
    let mut tail_buf: Vec<u8> = Vec::with_capacity(window_cap.min(256 * 1024));

    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        let slice = &chunk[..read];
        total_bytes = total_bytes.saturating_add(read as u64);
        newlines += slice
            .iter()
            .fold(0_usize, |acc, b| acc + usize::from(*b == b'\n'));
        last_byte = slice.last().copied();
        if window_cap > 0 {
            if slice.len() >= window_cap {
                tail_buf.clear();
                tail_buf.extend_from_slice(&slice[slice.len() - window_cap..]);
            } else {
                let overflow = tail_buf
                    .len()
                    .saturating_add(slice.len())
                    .saturating_sub(window_cap);
                if overflow > 0 {
                    tail_buf.drain(..overflow);
                }
                tail_buf.extend_from_slice(slice);
            }
        }
    }

    let total = newlines + usize::from(last_byte.is_some() && last_byte != Some(b'\n'));
    let dropped_prefix = total_bytes > u64::try_from(tail_buf.len()).unwrap_or(u64::MAX);
    // Advance past any leading UTF-8 continuation bytes so lossy decoding never
    // splits a multi-byte character when tail bytes were trimmed.
    let mut start = 0_usize;
    if dropped_prefix {
        while start < tail_buf.len() && (tail_buf[start] & 0b1100_0000) == 0b1000_0000 {
            start += 1;
        }
    }
    let mut tail = String::from_utf8_lossy(&tail_buf[start..]).into_owned();
    if dropped_prefix
        && let Some(first_nl) = tail.find('\n')
        && first_nl + 1 < tail.len()
    {
        // Drop the partial first line at the byte-cut boundary when full lines follow.
        tail.drain(..=first_nl);
    }
    if tail.len() > max_bytes {
        let excess = tail.len() - max_bytes;
        let mut cut = excess;
        while cut < tail.len() && !tail.is_char_boundary(cut) {
            cut += 1;
        }
        if let Some(nl_rel) = tail[cut..].find('\n')
            && cut + nl_rel + 1 < tail.len()
        {
            cut += nl_rel + 1;
        }
        tail.drain(..cut);
    }

    let mut lines: Vec<&str> = tail.split('\n').collect();
    if tail.ends_with('\n') {
        lines.pop();
    }
    let shown = lines.len().min(max_lines);
    let truncated = total_bytes > max_bytes as u64 || total > max_lines;
    let text = if lines.len() > max_lines {
        lines[lines.len() - max_lines..].join("\n")
    } else {
        tail
    };
    Ok((text, truncated, total, shown))
}

pub(super) async fn kill_tree(child: &mut Child, pid: u32) -> io::Result<ExitStatus> {
    #[cfg(unix)]
    {
        send_signal(pid, "-TERM");
        let deadline = Instant::now() + KILL_GRACE;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        send_signal(pid, "-KILL");
        let _ = child.kill().await;
    }
    #[cfg(windows)]
    {
        let pid = pid.to_string();
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let _ = child.kill().await;
    }
    child.wait().await
}

#[cfg(unix)]
pub(super) struct ProcessGroupGuard {
    pub(super) pid: u32,
}

#[cfg(unix)]
impl ProcessGroupGuard {
    pub(super) fn defuse(&mut self) {
        self.pid = 0;
    }

    pub(super) async fn reap_async(&mut self) {
        let pid = std::mem::replace(&mut self.pid, 0);
        if pid <= 1 {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            if group_has_survivors(pid) {
                send_signal(pid, "-TERM");
                if group_has_survivors(pid) {
                    send_signal(pid, "-KILL");
                }
            }
        })
        .await;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.pid > 1 {
            send_signal(self.pid, "-TERM");
            if group_has_survivors(self.pid) {
                send_signal(self.pid, "-KILL");
            }
        }
    }
}

#[cfg(unix)]
fn group_has_survivors(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn send_signal(pid: u32, signal: &str) {
    if pid <= 1 {
        return;
    }
    let _ = std::process::Command::new("kill")
        .args([signal, "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(unix)]
pub(super) fn signal_name(signal: i32) -> &'static str {
    match signal {
        2 => "SIGINT",
        3 => "SIGQUIT",
        6 => "SIGABRT",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        _ => "SIGUNKNOWN",
    }
}

pub(super) fn select_shell() -> (PathBuf, ShellKind) {
    #[cfg(windows)]
    {
        if let Some(path) = find_in_path("pwsh") {
            return (path, ShellKind::PowerShell);
        }
        if let Some(path) = find_in_path("powershell") {
            return (path, ShellKind::PowerShell);
        }
        if let Some(git) = find_in_path("git")
            && let Some(parent) = git.parent().and_then(Path::parent)
        {
            let bash = parent.join("bin").join("bash.exe");
            if bash.is_file() {
                return (bash, ShellKind::Posix);
            }
        }
        if let Some(comspec) = std::env::var_os("COMSPEC") {
            return (PathBuf::from(comspec), ShellKind::Cmd);
        }
        (PathBuf::from("cmd.exe"), ShellKind::Cmd)
    }
    #[cfg(unix)]
    {
        if let Some(shell) = std::env::var_os("SHELL") {
            let path = PathBuf::from(shell);
            if allowed_shell(&path) && path.is_file() {
                let kind = shell_kind(&path);
                return (path, kind);
            }
        }
        for candidate in ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return (path, ShellKind::Posix);
            }
        }
        (PathBuf::from("/bin/sh"), ShellKind::Posix)
    }
}

#[cfg(unix)]
fn allowed_shell(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(name.as_str(), "bash" | "sh" | "zsh" | "ksh")
}

#[cfg(unix)]
fn shell_kind(_path: &Path) -> ShellKind {
    ShellKind::Posix
}

/// Locate an executable on `PATH`. Windows shell discovery is the only caller:
/// on unix the shell is chosen by absolute path from `$SHELL` or a fixed list.
#[cfg(windows)]
fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            if Path::new(name).extension().is_none() {
                for extension in ["exe", "cmd", "bat", "com"] {
                    let candidate = directory.join(format!("{name}.{extension}"));
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

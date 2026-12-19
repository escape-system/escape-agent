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
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) enum ShellKind {
    Posix,
    PowerShell,
    Cmd,
}

/// Pure argument mapping per shell kind. Posix uses `-o pipefail` when the
/// selected shell accepts it; Cmd/PowerShell carry their headless flags.
pub(super) fn shell_args_pure(kind: ShellKind, pipefail: bool) -> &'static [&'static str] {
    match kind {
        ShellKind::Cmd => &["/c"],
        ShellKind::PowerShell => &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"],
        ShellKind::Posix => {
            if pipefail {
                &["-o", "pipefail", "-c"]
            } else {
                &["-c"]
            }
        }
    }
}

pub(super) fn shell_args_for(kind: ShellKind, shell: &Path) -> &'static [&'static str] {
    match kind {
        ShellKind::Posix => shell_args_pure(kind, crate::util::shell_supports_pipefail(shell)),
        ShellKind::PowerShell | ShellKind::Cmd => shell_args_pure(kind, false),
    }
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
        let taskkill = std::env::var_os("SystemRoot").map_or_else(
            || PathBuf::from("taskkill"),
            |root| PathBuf::from(root).join("System32").join("taskkill.exe"),
        );
        let pid = pid.to_string();
        let mut cmd = Command::new(taskkill);
        cmd.args(["/F", "/T", "/PID", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::util::hide_console_tokio(&mut cmd);
        let _ = cmd.status().await;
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
    let pathext = std::env::var_os("PATHEXT").map_or_else(
        || ".COM;.EXE;.BAT;.CMD".to_owned(),
        |value| value.to_string_lossy().into_owned(),
    );
    for directory in std::env::split_paths(&path) {
        for candidate in shell_lookup_candidates(&directory, name, &pathext) {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Candidate paths for a bare program name in one `PATH` directory, honoring
/// `PATHEXT` order on Windows. Pure so the ordering is testable on any host.
#[cfg(any(windows, test))]
fn shell_lookup_candidates(directory: &Path, name: &str, pathext: &str) -> Vec<PathBuf> {
    if Path::new(name).extension().is_some() {
        return vec![directory.join(name)];
    }
    let mut extensions: Vec<String> = pathext
        .split(';')
        .map(str::trim)
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            if extension.starts_with('.') {
                extension.to_owned()
            } else {
                format!(".{extension}")
            }
        })
        .collect();
    if extensions.is_empty() {
        for extension in [".COM", ".EXE", ".BAT", ".CMD"] {
            extensions.push(extension.to_owned());
        }
    }
    let mut candidates = Vec::with_capacity(extensions.len() + 1);
    candidates.push(directory.join(name));
    for extension in extensions {
        candidates.push(directory.join(format!("{name}{extension}")));
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_args_pure_covers_posix_and_windows_kinds() {
        assert_eq!(
            shell_args_pure(ShellKind::Posix, true),
            &["-o", "pipefail", "-c"]
        );
        assert_eq!(shell_args_pure(ShellKind::Posix, false), &["-c"]);
        assert_eq!(shell_args_pure(ShellKind::Cmd, false), &["/c"]);
        assert_eq!(
            shell_args_pure(ShellKind::PowerShell, false),
            &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"]
        );
    }

    #[test]
    fn shell_lookup_candidates_follow_pathext_order() {
        let dir = Path::new(r"C:\tools");
        let candidates = shell_lookup_candidates(dir, "pwsh", ".EXE;.CMD;.BAT");
        assert_eq!(
            candidates,
            vec![
                dir.join("pwsh"),
                dir.join("pwsh.EXE"),
                dir.join("pwsh.CMD"),
                dir.join("pwsh.BAT"),
            ]
        );
    }

    #[test]
    fn shell_lookup_candidates_keep_explicit_extension_and_defaults() {
        let dir = Path::new("/opt/bin");
        assert_eq!(
            shell_lookup_candidates(dir, "git.exe", ".EXE"),
            vec![dir.join("git.exe")]
        );
        let defaults = shell_lookup_candidates(dir, "node", "");
        assert_eq!(
            defaults,
            vec![
                dir.join("node"),
                dir.join("node.COM"),
                dir.join("node.EXE"),
                dir.join("node.BAT"),
                dir.join("node.CMD"),
            ]
        );
        let no_dots = shell_lookup_candidates(dir, "pwsh", "exe;cmd");
        assert_eq!(
            no_dots,
            vec![dir.join("pwsh"), dir.join("pwsh.exe"), dir.join("pwsh.cmd")]
        );
    }
}

//! Bounded shell command execution for deploy hooks, recipes and health gates.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::job::process_tree::{kill_tree, no_window};

/// Shell dialect used to execute a deploy command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeployShellKind {
    Posix,
    PowerShell,
    Cmd,
}

impl DeployShellKind {
    /// Argument vector for `command`.
    ///
    /// The command is passed verbatim as a single argument so spaces, quotes
    /// and shell metacharacters reach the shell unchanged.
    #[must_use]
    pub(super) fn args(self, command: &str) -> Vec<String> {
        match self {
            Self::Posix => vec!["-c".to_owned(), command.to_owned()],
            Self::PowerShell => vec![
                "-NoLogo".to_owned(),
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                command.to_owned(),
            ],
            Self::Cmd => vec!["/c".to_owned(), command.to_owned()],
        }
    }
}

/// Resolved deploy shell program and dialect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeployShell {
    pub(super) program: PathBuf,
    pub(super) kind: DeployShellKind,
}

/// Shell programs discovered on a host, kept injectable so selection order is
/// testable on any platform.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ShellCandidates {
    pub(super) pwsh: Option<PathBuf>,
    pub(super) powershell: Option<PathBuf>,
    pub(super) comspec: Option<PathBuf>,
}

/// Chooses the deploy shell.
///
/// Unix keeps POSIX `sh -c`. Windows prefers PowerShell (`pwsh`, then Windows
/// PowerShell), then `%COMSPEC%`, then `cmd.exe`.
#[must_use]
pub(super) fn select_shell_for(windows: bool, candidates: &ShellCandidates) -> DeployShell {
    if !windows {
        return DeployShell {
            program: PathBuf::from("sh"),
            kind: DeployShellKind::Posix,
        };
    }
    if let Some(pwsh) = &candidates.pwsh {
        return DeployShell {
            program: pwsh.clone(),
            kind: DeployShellKind::PowerShell,
        };
    }
    if let Some(powershell) = &candidates.powershell {
        return DeployShell {
            program: powershell.clone(),
            kind: DeployShellKind::PowerShell,
        };
    }
    if let Some(comspec) = &candidates.comspec {
        return DeployShell {
            program: comspec.clone(),
            kind: DeployShellKind::Cmd,
        };
    }
    DeployShell {
        program: PathBuf::from("cmd.exe"),
        kind: DeployShellKind::Cmd,
    }
}

fn select_shell() -> DeployShell {
    let candidates = current_candidates();
    select_shell_for(cfg!(windows), &candidates)
}

#[cfg(not(windows))]
fn current_candidates() -> ShellCandidates {
    ShellCandidates::default()
}

#[cfg(windows)]
fn current_candidates() -> ShellCandidates {
    ShellCandidates {
        pwsh: find_in_path("pwsh"),
        powershell: find_in_path("powershell"),
        comspec: std::env::var_os("COMSPEC").map(PathBuf::from),
    }
}

/// Resolves a bare program on `PATH`, honoring `PATHEXT` on Windows.
#[cfg(windows)]
fn find_in_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let pathext = std::env::var_os("PATHEXT").map_or_else(
        || {
            ["exe", "com", "bat", "cmd"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        },
        |value| parse_pathext(&value.to_string_lossy()),
    );
    find_in_path_with(program, &path, &pathext)
}

#[cfg(any(windows, test))]
fn parse_pathext(value: &str) -> Vec<String> {
    value
        .split(';')
        .filter_map(|entry| {
            let trimmed = entry.trim().trim_start_matches('.').to_ascii_lowercase();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .collect()
}

#[cfg(any(windows, test))]
fn find_in_path_with(program: &str, path: &std::ffi::OsStr, pathext: &[String]) -> Option<PathBuf> {
    let direct = Path::new(program);
    if direct.is_absolute() || direct.components().count() > 1 {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    let has_extension = direct.extension().is_some();
    for directory in std::env::split_paths(path) {
        let candidate = directory.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        if has_extension {
            continue;
        }
        for extension in pathext {
            let candidate = directory.join(format!("{program}.{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Runs `command` through the platform shell with a hard timeout, process-tree
/// teardown on timeout/cancellation and cancellation support.
pub(super) async fn run_shell(
    command: &str,
    cwd: &Path,
    env: Option<&BTreeMap<String, String>>,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("empty command".to_owned());
    }
    if cancel.is_cancelled() {
        return Err("deploy cancelled".to_owned());
    }
    let shell = select_shell();
    let args = shell.kind.args(command);
    let mut cmd = tokio::process::Command::new(&shell.program);
    cmd.args(&args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    no_window(&mut cmd);
    #[cfg(unix)]
    cmd.process_group(0);
    if let Some(env) = env {
        cmd.envs(env);
    }
    let child = cmd
        .spawn()
        .map_err(|error| format!("failed to run command `{}`: {error}", short(command)))?;
    let pid = child.id().unwrap_or(0);
    let timeout_ms = timeout_ms.max(1);
    let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);
    let output = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            kill_tree(pid).await;
            return Err("deploy cancelled".to_owned());
        }
        () = &mut deadline => {
            kill_tree(pid).await;
            return Err(format!("command timed out after {timeout_ms} ms: `{}`", short(command)));
        }
        result = child.wait_with_output() => result.map_err(|error| format!("failed to run command `{}`: {error}", short(command)))?,
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let code = output.status.code().unwrap_or(-1);
    if code != 0 {
        return Err(format!(
            "command `{}` exited with status {}{}",
            short(command),
            code,
            tail_suffix(&stderr)
                .or_else(|| tail_suffix(&stdout))
                .unwrap_or_default()
        ));
    }
    let _ = (stdout, stderr);
    Ok(())
}

fn short(command: &str) -> String {
    let trimmed = command.trim();
    if trimmed.chars().count() <= 80 {
        trimmed.to_owned()
    } else {
        let head: String = trimmed.chars().take(77).collect();
        format!("{head}...")
    }
}

fn tail_suffix(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(300)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Some(format!(": {tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates() -> ShellCandidates {
        ShellCandidates {
            pwsh: Some(PathBuf::from("/opt/pwsh/pwsh")),
            powershell: Some(PathBuf::from("powershell.exe")),
            comspec: Some(PathBuf::from("C:/Windows/System32/cmd.exe")),
        }
    }

    #[test]
    fn unix_always_selects_posix_sh() {
        let selected = select_shell_for(false, &candidates());
        assert_eq!(selected.program, PathBuf::from("sh"));
        assert_eq!(selected.kind, DeployShellKind::Posix);
        assert_eq!(
            selected.kind.args("echo ok"),
            vec!["-c".to_owned(), "echo ok".to_owned()]
        );
    }

    #[test]
    fn windows_prefers_pwsh_then_powershell_then_comspec_then_cmd() {
        let selected = select_shell_for(true, &candidates());
        assert_eq!(selected.program, PathBuf::from("/opt/pwsh/pwsh"));
        assert_eq!(selected.kind, DeployShellKind::PowerShell);

        let mut only_powershell = candidates();
        only_powershell.pwsh = None;
        let selected = select_shell_for(true, &only_powershell);
        assert_eq!(selected.program, PathBuf::from("powershell.exe"));
        assert_eq!(selected.kind, DeployShellKind::PowerShell);

        let mut only_comspec = only_powershell;
        only_comspec.powershell = None;
        let selected = select_shell_for(true, &only_comspec);
        assert_eq!(
            selected.program,
            PathBuf::from("C:/Windows/System32/cmd.exe")
        );
        assert_eq!(selected.kind, DeployShellKind::Cmd);

        let selected = select_shell_for(true, &ShellCandidates::default());
        assert_eq!(selected.program, PathBuf::from("cmd.exe"));
        assert_eq!(selected.kind, DeployShellKind::Cmd);
    }

    #[test]
    fn shell_args_preserve_command_quoting_and_metacharacters() {
        let command = r#"echo "a b" && exit 7 | grep -q 'x;y'"#;
        assert_eq!(
            DeployShellKind::Posix.args(command),
            vec!["-c".to_owned(), command.to_owned()]
        );
        assert_eq!(
            DeployShellKind::PowerShell.args(command),
            vec![
                "-NoLogo".to_owned(),
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                command.to_owned()
            ]
        );
        assert_eq!(
            DeployShellKind::Cmd.args(command),
            vec!["/c".to_owned(), command.to_owned()]
        );
        for kind in [
            DeployShellKind::Posix,
            DeployShellKind::PowerShell,
            DeployShellKind::Cmd,
        ] {
            let args = kind.args(command);
            assert_eq!(
                args.last().map(String::as_str),
                Some(command),
                "command must remain a single verbatim argv element for {kind:?}"
            );
        }
    }

    #[test]
    fn pathext_lookup_resolves_windows_shims_in_order() {
        let directory = tempfile::tempdir().expect("tempdir");
        std::fs::write(directory.path().join("powershell.cmd"), "shim").unwrap();
        std::fs::write(directory.path().join("powershell.exe"), "exe").unwrap();
        let path = std::env::join_paths([directory.path()]).expect("path");
        let pathext = parse_pathext(".EXE;.CMD;.BAT;");
        assert_eq!(
            pathext,
            vec!["exe".to_owned(), "cmd".to_owned(), "bat".to_owned()]
        );
        assert_eq!(
            find_in_path_with("powershell", &path, &pathext),
            Some(directory.path().join("powershell.exe"))
        );
        assert_eq!(
            find_in_path_with("powershell", &path, &["cmd".to_owned()]),
            Some(directory.path().join("powershell.cmd"))
        );
        assert_eq!(
            find_in_path_with("powershell.cmd", &path, &pathext),
            Some(directory.path().join("powershell.cmd"))
        );
        let absolute = directory.path().join("powershell.exe");
        assert_eq!(
            find_in_path_with(absolute.to_string_lossy().as_ref(), &path, &pathext),
            Some(absolute)
        );
        assert_eq!(find_in_path_with("missing-shell", &path, &pathext), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_returns_promptly_and_tears_down_the_child() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let trigger = cancel.clone();
        let task = tokio::spawn({
            let cwd = directory.path().to_path_buf();
            async move { run_shell("sleep 30", &cwd, None, 30_000, &trigger).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = tokio::time::Instant::now();
        cancel.cancel();
        let result = task.await.expect("task joins");
        assert_eq!(result, Err("deploy cancelled".to_owned()));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancel took {:?}",
            started.elapsed()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failing_command_reports_tail_of_stderr() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let error = run_shell(
            "echo boom >&2; exit 7",
            directory.path(),
            None,
            5_000,
            &cancel,
        )
        .await
        .expect_err("failing command");
        assert!(error.contains("status 7"), "{error}");
        assert!(error.contains("boom"), "{error}");
    }
}

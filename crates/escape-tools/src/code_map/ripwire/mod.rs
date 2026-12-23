//! Opportunistic ripwire delegation: binary discovery, invocation flags, and a hard-timeout child process runner.

mod install;
mod output;
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;
use tokio_util::sync::CancellationToken;

pub use install::{
    MAX_RIPWIRE_ARCHIVE_BYTES, RIPWIRE_AUTO_INSTALL_ENV, RIPWIRE_GITHUB_REPO,
    RIPWIRE_PINNED_VERSION, RIPWIRE_RELEASE_BASE_ENV, RipwireInstallError, auto_install_enabled,
    ensure_ripwire_installed, install_ripwire_from_base, managed_ripwire_path,
};
pub(crate) use output::{compact_ripwire_cli_output, trimmed_stderr};
pub(super) use output::{strip_comments_and_blank_runs, trim_analyze_xml_to_budget};

/// One-line installation command for `redhat-et/ripwire` (zero-dep C++23 graph context engine).
pub const RIPWIRE_INSTALL_CMD: &str = r#"RIPWIRE_REPO=redhat-et/ripwire bash -c "$(curl -fsSL https://raw.githubusercontent.com/redhat-et/ripwire/main/scripts/install.sh)""#;

/// Environment override for the hard ripwire timeout, in milliseconds.
pub const RIPWIRE_TIMEOUT_ENV: &str = "ESCAPE_RIPWIRE_TIMEOUT_MS";
/// Default hard timeout for a single warm ripwire invocation.
pub const DEFAULT_RIPWIRE_TIMEOUT_MS: u64 = 30_000;
/// Environment override for a cold-start ripwire parse + first RPC timeout, in milliseconds.
pub const RIPWIRE_COLD_TIMEOUT_ENV: &str = "ESCAPE_RIPWIRE_COLD_TIMEOUT_MS";
/// Default timeout for a cold-start ripwire daemon (initial full-repo parse + first RPC).
pub const DEFAULT_RIPWIRE_COLD_TIMEOUT_MS: u64 = 120_000;

/// Arguments passed to ripwire, plus the parsed form of the caller's request.
///
/// The flag set is **mode dependent** because ripwire reads different budgets
/// per verb. Measured on ripwire 0.6.8 over `crates/escape-tools/src`:
///
/// - `--for=TASK --max-tokens=300` exits 0 but emits the *full* bundle
///   (`--max-tokens is not read by --for`, 6825 B for 300/1200/absent alike).
/// - `--for=TASK --top-k=5` also exits 0 with the same 6825 B and a warning
///   (`--top-k is not read by --for`).
/// - `--for=TASK --token-budget=300` is honoured: 2047 B against 6825 B
///   unbudgeted, with no warning, so `--token-budget` is the only budget flag
///   the task lens reads.
/// - Without `--for`, `--max-tokens=300` gives 1357 B and `--max-tokens=3000`
///   gives 5274 B, while a bare `--token-budget=300` exits 3 (hard gate
///   exceeded), so the default map reads `--max-tokens`, not `--token-budget`.
/// - Without `--for`, `--top-k=5` gives 2022 B of ranked rows and
///   `--top-k=100` gives 8879 B, so the default map does read `--top-k`.
/// - With `--for`, `--limit=N` is accepted but switches the document schema
///   from the `<ctx>` bundle to `ripwire.candidate-page/v1`, and it is refused
///   together with `--detail`. The task lens therefore gets no row window: the
///   budget is the only bound, and `limit` caps the default/native maps only.
///
/// Passing the unread flag is not harmless: it changes nothing but writes a
/// warning to stderr that a status-only check never sees.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RipwireInvocation {
    args: Vec<String>,
}

impl RipwireInvocation {
    fn new(target: &Path, query: &str, max_tokens: usize, limit: usize) -> Self {
        let mut args = vec![target.to_string_lossy().into_owned()];
        if query.is_empty() {
            // Default ranked map: this verb has no task lens, so the token
            // budget and the row window are both honoured.
            args.push(format!("--max-tokens={max_tokens}"));
            args.push(format!("--top-k={limit}"));
        } else {
            // Task lens: --token-budget is the only budget flag it reads.
            // --max-tokens and --top-k are accepted but ignored with a warning.
            args.push(format!("--for={query}"));
            args.push(format!("--token-budget={max_tokens}"));
        }
        Self { args }
    }
}

#[derive(Debug)]
pub(crate) struct RipwireOutput {
    pub(crate) stdout: String,
    pub(crate) stderr: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum RipwireFailure {
    /// The child was still running when the deadline elapsed; it was killed.
    Timeout { timeout: Duration },
    /// The child could not be started at all.
    Spawn { message: String },
    /// The child ran and exited non-zero.
    Exit { code: Option<i32>, stderr: Vec<u8> },
}

fn parse_positive_ms(raw: Option<&OsStr>) -> Option<u64> {
    raw.and_then(OsStr::to_str)
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
}

/// Hard timeout for one warm ripwire run, overridable with
/// [`RIPWIRE_TIMEOUT_ENV`]. A non-numeric or zero value falls back to the
/// default rather than disabling the guard.
fn ripwire_timeout_ms(raw: Option<&OsStr>) -> u64 {
    parse_positive_ms(raw).unwrap_or(DEFAULT_RIPWIRE_TIMEOUT_MS)
}

/// Cold-start timeout for initial full-repo parse + first RPC.
///
/// Precedence: explicit [`RIPWIRE_COLD_TIMEOUT_ENV`], then explicit
/// [`RIPWIRE_TIMEOUT_ENV`] (so short test timeouts remain honored), else
/// [`DEFAULT_RIPWIRE_COLD_TIMEOUT_MS`].
fn ripwire_cold_timeout_ms(cold_raw: Option<&OsStr>, warm_raw: Option<&OsStr>) -> u64 {
    parse_positive_ms(cold_raw)
        .or_else(|| parse_positive_ms(warm_raw))
        .unwrap_or(DEFAULT_RIPWIRE_COLD_TIMEOUT_MS)
}

pub(crate) fn configured_ripwire_timeout() -> Duration {
    let raw = std::env::var_os(RIPWIRE_TIMEOUT_ENV);
    Duration::from_millis(ripwire_timeout_ms(raw.as_deref()))
}

pub(crate) fn configured_ripwire_cold_timeout() -> Duration {
    let cold_raw = std::env::var_os(RIPWIRE_COLD_TIMEOUT_ENV);
    let warm_raw = std::env::var_os(RIPWIRE_TIMEOUT_ENV);
    Duration::from_millis(ripwire_cold_timeout_ms(
        cold_raw.as_deref(),
        warm_raw.as_deref(),
    ))
}

pub(in crate::code_map) const ALLOWED_RIPWIRE_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "NO_COLOR",
    // Windows system variables required for CreateProcess, DLL lookup and
    // user-profile/AppData discovery; `env_clear` strips them unless passed.
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "TEMP",
    "TMP",
    "COMSPEC",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "HOMEDRIVE",
    "HOMEPATH",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "PUBLIC",
    "ALLUSERSPROFILE",
];

/// Pure env passlist check for `ripwire` children. `RIPWIRE_*` overrides are
/// always forwarded; Windows env names are case-insensitive.
fn is_allowed_ripwire_env_for(name: &str, windows: bool) -> bool {
    if ALLOWED_RIPWIRE_ENV_VARS.iter().any(|allowed| {
        if windows {
            allowed.eq_ignore_ascii_case(name)
        } else {
            *allowed == name
        }
    }) {
        return true;
    }
    if windows {
        name.get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("RIPWIRE_"))
    } else {
        name.starts_with("RIPWIRE_")
    }
}

pub(in crate::code_map) fn is_allowed_ripwire_env(name: &str) -> bool {
    is_allowed_ripwire_env_for(name, cfg!(windows))
}

/// Run ripwire with a hard deadline and optional cancellation token.
/// Run ripwire with a hard deadline and optional cancellation token.
///
/// Both pipes are drained on dedicated blocking tasks so a child that fills a
/// pipe buffer cannot deadlock the wait loop, and `kill_on_drop` guarantees the
/// process dies when the future is dropped (caller cancelled, timeout fired).
pub(super) async fn run_ripwire_with_cancel(
    binary: &Path,
    target: &Path,
    query: &str,
    max_tokens: usize,
    limit: usize,
    scip_path: Option<&Path>,
    cancel: Option<&CancellationToken>,
) -> Result<RipwireOutput, RipwireFailure> {
    let invocation = RipwireInvocation::new(target, query, max_tokens, limit);
    let mut args = invocation.args;
    if let Some(scip) = scip_path {
        args.push(format!("--scip={}", scip.display()));
    }
    run_ripwire_args_with_allowed_exit_cancellable(binary, &args, &[], cancel).await
}

/// Run `ripwire` CLI map with explicit `--rank-by`, optional `--in=REL`, and optional `--scip`.
#[expect(
    clippy::too_many_arguments,
    reason = "Internal rank-by helper matching CLI flags."
)]
pub(super) async fn run_ripwire_rank_by_cli_with_cancel(
    binary: &Path,
    root: &Path,
    rank_mode: &str,
    rel_scope: Option<&str>,
    max_tokens: usize,
    limit: usize,
    scip_path: Option<&Path>,
    cancel: Option<&CancellationToken>,
) -> Result<RipwireOutput, RipwireFailure> {
    let mut args = vec![
        root.to_string_lossy().into_owned(),
        format!("--rank-by={rank_mode}"),
        format!("--max-tokens={max_tokens}"),
        format!("--top-k={limit}"),
    ];
    if let Some(scope) = rel_scope {
        args.push(format!("--in={scope}"));
    }
    if let Some(scip) = scip_path {
        args.push(format!("--scip={}", scip.display()));
    }
    run_ripwire_args_with_allowed_exit_cancellable(binary, &args, &[], cancel).await
}

/// Run `ripwire` with explicit CLI arguments under [`configured_ripwire_timeout`].
pub(crate) async fn run_ripwire_args<S: AsRef<OsStr>>(
    binary: &Path,
    args: &[S],
) -> Result<RipwireOutput, RipwireFailure> {
    run_ripwire_args_with_allowed_exit_cancellable(binary, args, &[], None).await
}

/// Variant of [`run_ripwire_args`] accepting non-zero informational exit codes (e.g. `--test-gate` exit 4).
pub(crate) async fn run_ripwire_args_with_allowed_exit<S: AsRef<OsStr>>(
    binary: &Path,
    args: &[S],
    allowed_exit_codes: &[i32],
) -> Result<RipwireOutput, RipwireFailure> {
    run_ripwire_args_with_allowed_exit_cancellable(binary, args, allowed_exit_codes, None).await
}

async fn spawn_ripwire_child<S: AsRef<OsStr>>(
    binary: &Path,
    args: &[S],
    cancel: Option<&CancellationToken>,
) -> Result<tokio::process::Child, RipwireFailure> {
    const BUSY_EXEC_ATTEMPTS: u32 = 40;
    const BUSY_EXEC_BACKOFF: Duration = Duration::from_millis(5);

    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        let mut cmd = Command::new(binary);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .kill_on_drop(true);
        for (key, val) in std::env::vars_os() {
            if key
                .to_str()
                .is_some_and(|name| is_allowed_ripwire_env_for(name, cfg!(windows)))
            {
                cmd.env(key, val);
            }
        }
        #[cfg(windows)]
        crate::util::hide_console_tokio(&mut cmd);
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempt < BUSY_EXEC_ATTEMPTS =>
            {
                if let Some(tok) = cancel {
                    tokio::select! {
                        () = tok.cancelled() => {
                            return Err(RipwireFailure::Spawn {
                                message: "Tool execution cancelled".to_owned(),
                            });
                        }
                        () = tokio::time::sleep(BUSY_EXEC_BACKOFF) => {}
                    }
                } else {
                    tokio::time::sleep(BUSY_EXEC_BACKOFF).await;
                }
            }
            Err(error) => {
                return Err(RipwireFailure::Spawn {
                    message: format!("failed to start {}: {error}", binary.display()),
                });
            }
        }
    }
}

/// Run `ripwire` with explicit CLI arguments, explicit timeout, and optional cancellation.
pub(in crate::code_map) async fn run_ripwire_args_with_timeout_cancellable<S: AsRef<OsStr>>(
    binary: &Path,
    args: &[S],
    allowed_exit_codes: &[i32],
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<RipwireOutput, RipwireFailure> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RipwireFailure::Spawn {
            message: "Tool execution cancelled".to_owned(),
        });
    }

    let mut child = spawn_ripwire_child(binary, args, cancel).await?;

    let stdout = child.stdout.take().ok_or_else(|| RipwireFailure::Spawn {
        message: "ripwire stdout pipe unavailable".to_string(),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| RipwireFailure::Spawn {
        message: "ripwire stderr pipe unavailable".to_string(),
    })?;
    let stdout_task = tokio::spawn(read_to_end(stdout));
    let stderr_task = tokio::spawn(read_to_end(stderr));

    let status = if let Some(tok) = cancel {
        tokio::select! {
            () = tok.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                return Err(RipwireFailure::Spawn {
                    message: "Tool execution cancelled".to_owned(),
                });
            }
            res = tokio::time::timeout(timeout, child.wait()) => res,
        }
    } else {
        tokio::time::timeout(timeout, child.wait()).await
    };

    let status = match status {
        Ok(Ok(status)) => status,
        Ok(Err(error)) => {
            let _ = child.kill().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(RipwireFailure::Spawn {
                message: format!("failed to wait for ripwire: {error}"),
            });
        }
        Err(_) => {
            let _ = child.kill().await;
            // kill() reaps, so wait() returns immediately; this also lets the
            // pipe readers observe EOF instead of blocking forever.
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(RipwireFailure::Timeout { timeout });
        }
    };

    let stdout = join_reader(stdout_task).await;
    let stderr = join_reader(stderr_task).await;
    let allowed_nonzero = status
        .code()
        .is_some_and(|code| allowed_exit_codes.contains(&code));
    if status.success() || allowed_nonzero {
        Ok(RipwireOutput {
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr,
        })
    } else {
        Err(RipwireFailure::Exit {
            code: status.code(),
            stderr,
        })
    }
}

async fn run_ripwire_args_with_allowed_exit_cancellable<S: AsRef<OsStr>>(
    binary: &Path,
    args: &[S],
    allowed_exit_codes: &[i32],
    cancel: Option<&CancellationToken>,
) -> Result<RipwireOutput, RipwireFailure> {
    run_ripwire_args_with_timeout_cancellable(
        binary,
        args,
        allowed_exit_codes,
        configured_ripwire_timeout(),
        cancel,
    )
    .await
}

async fn read_to_end(mut reader: impl tokio::io::AsyncRead + Unpin) -> Vec<u8> {
    let mut buffer = Vec::new();
    let _ = tokio::io::AsyncReadExt::read_to_end(&mut reader, &mut buffer).await;
    buffer
}

async fn join_reader(task: tokio::task::JoinHandle<Vec<u8>>) -> Vec<u8> {
    match task.await {
        Ok(bytes) => bytes,
        // A killed child closes its pipes; an aborted reader contributes
        // nothing rather than failing the whole call.
        Err(error) if error.is_cancelled() => Vec::new(),
        Err(_) => Vec::new(),
    }
}

/// Resolve candidates for [`find_ripwire_binary`] from explicit env values so
/// discovery is unit-testable without mutating the process environment.
///
/// Order: explicit `RIPWIRE_PATH`, managed install path, `$HOME/.local/bin/ripwire`
/// (plus `PATHEXT` names on Windows), then every `PATH` entry in order.
fn ripwire_candidates(
    ripwire_path: Option<&OsStr>,
    managed_path: Option<&Path>,
    home: Option<&OsStr>,
    path_var: Option<&OsStr>,
    pathext: Option<&str>,
    windows: bool,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(custom) = ripwire_path.filter(|path| !path.is_empty()) {
        candidates.push(PathBuf::from(custom));
    }
    if let Some(managed) = managed_path {
        candidates.push(managed.to_path_buf());
    }
    if let Some(home) = home.filter(|home| !home.is_empty()) {
        append_ripwire_names(
            &PathBuf::from(home).join(".local").join("bin"),
            pathext,
            windows,
            &mut candidates,
        );
    }
    if let Some(path_var) = path_var {
        for directory in std::env::split_paths(path_var) {
            if directory.as_os_str().is_empty() {
                continue;
            }
            append_ripwire_names(&directory, pathext, windows, &mut candidates);
        }
    }
    candidates
}

/// Append the candidate file names for one directory: `ripwire` on non-Windows,
/// `ripwire<PATHEXT>` in PATHEXT order (then bare `ripwire`) on Windows.
fn append_ripwire_names(
    directory: &Path,
    pathext: Option<&str>,
    windows: bool,
    candidates: &mut Vec<PathBuf>,
) {
    if !windows {
        candidates.push(directory.join("ripwire"));
        return;
    }
    let mut extensions: Vec<String> = pathext
        .unwrap_or("")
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
    for extension in extensions {
        candidates.push(directory.join(format!("ripwire{extension}")));
    }
    candidates.push(directory.join("ripwire"));
}

fn select_home<'a>(
    home: Option<&'a OsStr>,
    userprofile: Option<&'a OsStr>,
    windows: bool,
) -> Option<&'a OsStr> {
    if let Some(home) = home.filter(|value| !value.is_empty()) {
        return Some(home);
    }
    if windows {
        return userprofile.filter(|value| !value.is_empty());
    }
    None
}

/// Whether `path` names a regular file the current user may execute.
///
/// Discovery must not accept a readable-but-not-executable `ripwire`: spawning
/// it would fail with `EACCES` and turn every `map` into a spawn error.
#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    has_execute_permission(&metadata)
}

/// The platform's execute rule for an already-known regular file.
///
/// Split out so neither target collapses into `clippy::needless_bool`: on
/// non-unix the rule is just "it is a regular file", and an inline `true` tail
/// after the `is_file` guard would be flagged there.
#[cfg(unix)]
fn has_execute_permission(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o111 != 0
}

/// Windows has no POSIX execute bit, so a regular file is spawnable as-is.
#[cfg(not(unix))]
fn has_execute_permission(metadata: &fs::Metadata) -> bool {
    metadata.is_file()
}

/// Pure discovery core: every environment input is a parameter so the search
/// order and the executability rule are testable without touching the process
/// environment (which edition 2024 only allows through `unsafe`).
fn resolve_ripwire_binary_for(
    ripwire_path: Option<&OsStr>,
    managed_path: Option<&Path>,
    home: Option<&OsStr>,
    path_var: Option<&OsStr>,
    pathext: Option<&str>,
    windows: bool,
) -> Option<PathBuf> {
    ripwire_candidates(ripwire_path, managed_path, home, path_var, pathext, windows)
        .into_iter()
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(all(test, unix))]
fn resolve_ripwire_binary(
    ripwire_path: Option<&OsStr>,
    home: Option<&OsStr>,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    let pathext = pathext_from_env();
    resolve_ripwire_binary_for(
        ripwire_path,
        None,
        home,
        path_var,
        pathext.as_deref(),
        cfg!(windows),
    )
}

fn pathext_from_env() -> Option<String> {
    if cfg!(windows) {
        std::env::var_os("PATHEXT").map(|value| value.to_string_lossy().into_owned())
    } else {
        None
    }
}

pub(crate) fn find_ripwire_binary() -> Option<PathBuf> {
    let ripwire_path = std::env::var_os("RIPWIRE_PATH");
    let managed = managed_ripwire_path();
    let home = std::env::var_os("HOME");
    let userprofile = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        None
    };
    let home = select_home(home.as_deref(), userprofile.as_deref(), cfg!(windows));
    let path_var = std::env::var_os("PATH");
    let pathext = pathext_from_env();
    resolve_ripwire_binary_for(
        ripwire_path.as_deref(),
        Some(managed.as_path()),
        home,
        path_var.as_deref(),
        pathext.as_deref(),
        cfg!(windows),
    )
}

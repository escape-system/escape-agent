//! Windows command resolution (`.cmd`/`.bat` shims) and `cmd.exe` quoting.
//!
//! On Windows, npm-installed runtimes (`bun.cmd`, `node.cmd`) and any
//! configured `plugin_host.command` may be batch shims. `CreateProcessW`
//! cannot execute a `.cmd`/`.bat` file and does not search `PATH` for
//! extensionless names with `PATHEXT`, so the program is resolved first and
//! batch targets are launched through `cmd.exe /D /S /C "<command>"`.
//! Non-Windows targets keep the original program and arguments unchanged.
//!
//! The helpers are pure and platform-agnostic: callers pass `windows =
//! cfg!(windows)` plus the explicit `PATH`/`PATHEXT`/`COMSPEC` values, so the
//! Windows rules are unit-tested on every host.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Fallback used when `PATHEXT` is unset or empty.
pub const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// The resolved launch plan for a child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// Program passed to `Command::new`.
    pub program: PathBuf,
    /// Arguments passed to `Command::args` when `raw_cmd_line` is `None`.
    pub args: Vec<String>,
    /// On Windows, the raw command line appended to `cmd.exe` with
    /// `raw_arg`: `/D /S /C "<quoted script and arguments>"`.
    pub raw_cmd_line: Option<String>,
}

/// Normalize a `PATHEXT` value into lowercase dot-prefixed extensions.
#[must_use]
pub fn split_pathext(pathext: Option<&str>) -> Vec<String> {
    let raw = pathext
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_PATHEXT);
    let mut extensions = parse_pathext(raw);
    if extensions.is_empty() {
        extensions = parse_pathext(DEFAULT_PATHEXT);
    }
    extensions
}

fn parse_pathext(raw: &str) -> Vec<String> {
    let mut extensions = Vec::new();
    for part in raw.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let extension = if part.starts_with('.') {
            part.to_ascii_lowercase()
        } else {
            format!(".{}", part.to_ascii_lowercase())
        };
        if !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    extensions
}

/// Whether `program` contains a path separator or drive prefix.
#[must_use]
pub fn has_path_component(program: &str) -> bool {
    program.contains('/') || program.contains('\\') || program.as_bytes().get(1) == Some(&b':')
}

/// Whether `path` names a `.cmd` or `.bat` batch script (ASCII
/// case-insensitive).
#[must_use]
pub fn is_batch_script(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// Look up `key` in explicit environment entries. On Windows names are ASCII
/// case-insensitive; an exact match wins.
#[must_use]
pub fn find_env<'a>(
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    key: &str,
    windows: bool,
) -> Option<&'a str> {
    let mut folded = None;
    for (name, value) in entries {
        if name == key {
            return Some(value);
        }
        if windows && folded.is_none() && name.eq_ignore_ascii_case(key) {
            folded = Some(value);
        }
    }
    folded
}

/// Resolve `program` against `directories` (the `PATH` entries) using
/// `PATHEXT` for extensionless names. Returns the original program unchanged
/// when no file matches.
#[must_use]
pub fn resolve_program(program: &str, directories: &[PathBuf], pathext: Option<&str>) -> PathBuf {
    let path = Path::new(program);
    if !has_path_component(program) {
        let names = candidate_names(program, pathext);
        for directory in directories {
            for name in &names {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
        return path.to_path_buf();
    }
    if path.is_file() {
        return path.to_path_buf();
    }
    if path.extension().is_none() {
        for extension in split_pathext(pathext) {
            let mut candidate = path.as_os_str().to_os_string();
            candidate.push(&extension);
            let candidate = PathBuf::from(candidate);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path.to_path_buf()
}

fn candidate_names(program: &str, pathext: Option<&str>) -> Vec<String> {
    if Path::new(program).extension().is_some() {
        return vec![program.to_owned()];
    }
    split_pathext(pathext)
        .into_iter()
        .map(|extension| format!("{program}{extension}"))
        .collect()
}

fn needs_bat_quotes(arg: &str) -> bool {
    if arg.is_empty() || arg.ends_with('\\') {
        return true;
    }
    arg.chars().any(|ch| {
        !(ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '#' | '$' | '*' | '+' | '-' | '.' | '/' | ':' | '?' | '@' | '\\' | '_'
            ))
    })
}

/// Quote one argument for a batch script invoked through `cmd.exe`.
///
/// Mirrors the escaping Rust's standard library applies to batch files:
/// embedded quotes are doubled, backslashes before a quote (or before the
/// closing quote) are escaped, and `%` is defused so `%VAR%` is not expanded.
fn quote_bat_arg(arg: &str) -> String {
    let quote = needs_bat_quotes(arg);
    let mut out = String::with_capacity(arg.len() + 2);
    if quote {
        out.push('"');
    }
    let mut backslashes: usize = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else {
            if ch == '"' {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push('"');
            } else if ch == '%' {
                out.push_str("%%cd:~,");
            }
            backslashes = 0;
        }
        out.push(ch);
    }
    if quote {
        for _ in 0..backslashes {
            out.push('\\');
        }
        out.push('"');
    }
    out
}

/// Build the quoted `<script> <args...>` text appended after
/// `cmd.exe /D /S /C`.
///
/// # Errors
///
/// Returns a message when the script path or an argument cannot be represented
/// safely on a `cmd.exe` command line (embedded `"`/`^`/`%` in the script
/// path, a trailing backslash in the script path, newlines, or a non-Unicode
/// script path).
pub fn build_bat_command_line(program: &Path, args: &[String]) -> Result<String, String> {
    let program_text = program
        .to_str()
        .ok_or_else(|| "batch script path is not valid Unicode".to_owned())?;
    if program_text.is_empty()
        || program_text.contains(['"', '^', '%', '\r', '\n'])
        || program_text.ends_with('\\')
    {
        return Err(format!(
            "batch script path cannot be launched safely through cmd.exe: {program_text}"
        ));
    }
    let mut command = format!("\"{program_text}\"");
    for arg in args {
        if arg.contains(['\r', '\n']) {
            return Err("batch script arguments cannot contain newlines".to_owned());
        }
        command.push(' ');
        command.push_str(&quote_bat_arg(arg));
    }
    Ok(command)
}

/// Plan how to launch `program` with `args`.
///
/// On non-Windows (`windows == false`) the program and arguments are returned
/// unchanged. On Windows the program is resolved on `path` honoring `pathext`;
/// batch shims are launched through `cmd.exe /D /S /C`; everything else is
/// spawned directly.
///
/// # Errors
///
/// Returns a message when a batch shim cannot be quoted safely for `cmd.exe`.
pub fn plan_launch(
    program: &str,
    args: &[String],
    path: Option<&OsStr>,
    pathext: Option<&str>,
    comspec: Option<&str>,
    windows: bool,
) -> Result<LaunchPlan, String> {
    if !windows {
        return Ok(LaunchPlan {
            program: PathBuf::from(program),
            args: args.to_vec(),
            raw_cmd_line: None,
        });
    }
    let directories: Vec<PathBuf> = path
        .map(|value| std::env::split_paths(value).collect())
        .unwrap_or_default();
    let resolved = resolve_program(program, &directories, pathext);
    if is_batch_script(&resolved) && resolved.is_file() {
        let body = build_bat_command_line(&resolved, args)?;
        let command = comspec
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("cmd.exe");
        return Ok(LaunchPlan {
            program: PathBuf::from(command),
            args: Vec::new(),
            raw_cmd_line: Some(format!("/D /S /C \"{body}\"")),
        });
    }
    Ok(LaunchPlan {
        program: resolved,
        args: args.to_vec(),
        raw_cmd_line: None,
    })
}

/// Kill a child process and, on Windows, its process tree.
///
/// Batch shims launched through `cmd.exe` can start grandchildren (for
/// example `bun`/`node`); `taskkill /T /F` reaps the tree before the direct
/// child is killed.
pub fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut taskkill = std::process::Command::new("taskkill");
        taskkill
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = taskkill.status();
    }
    let _ = child.start_kill();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "escape-win-command-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn touch(&self, relative: &str) -> PathBuf {
            let path = self.0.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create parent");
            }
            std::fs::write(&path, b"").expect("write temp file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pathext_defaults_and_normalizes() {
        assert_eq!(split_pathext(None), [".com", ".exe", ".bat", ".cmd"]);
        assert_eq!(split_pathext(Some("")), [".com", ".exe", ".bat", ".cmd"]);
        assert_eq!(split_pathext(Some(";;")), [".com", ".exe", ".bat", ".cmd"]);
        assert_eq!(split_pathext(Some("cmd; .EXE;;.cmd")), [".cmd", ".exe"]);
    }

    #[test]
    fn detects_batch_extensions_case_insensitively() {
        assert!(is_batch_script(Path::new("C:\\x\\npx.cmd")));
        assert!(is_batch_script(Path::new("NPX.CMD")));
        assert!(is_batch_script(Path::new("a.bat")));
        assert!(!is_batch_script(Path::new("a.expr")));
        assert!(!is_batch_script(Path::new("a.cmd.exe")));
        assert!(!is_batch_script(Path::new("cmd")));
    }

    #[test]
    fn non_windows_plan_is_unchanged() {
        let plan =
            plan_launch("npx", &["--yes".to_string()], None, None, None, false).expect("plan");
        assert_eq!(plan.program, PathBuf::from("npx"));
        assert_eq!(plan.args, ["--yes"]);
        assert!(plan.raw_cmd_line.is_none());
    }

    #[test]
    fn resolves_bare_command_on_path_honoring_pathext_order() {
        let dir = TempDir::new("pathext");
        let cmd = dir.touch("tool.cmd");
        let bat = dir.touch("tool.bat");
        let joined = std::env::join_paths([&dir.0]).expect("join path");
        let plan = plan_launch("tool", &[], Some(&joined), None, None, true).expect("plan");
        assert_eq!(plan.program, PathBuf::from("cmd.exe"));
        let raw = plan.raw_cmd_line.expect("wrapped");
        assert!(raw.starts_with("/D /S /C \""), "{raw}");
        assert!(raw.ends_with('"'), "{raw}");
        assert!(raw.contains(&bat.to_string_lossy().into_owned()), "{raw}");
        assert!(!raw.contains(&cmd.to_string_lossy().into_owned()), "{raw}");

        let exe = dir.touch("tool.exe");
        let plan = plan_launch("tool", &[], Some(&joined), None, None, true).expect("plan");
        assert_eq!(plan.program, exe);
        assert!(plan.raw_cmd_line.is_none());
    }

    #[test]
    fn pathext_override_controls_resolution() {
        let dir = TempDir::new("pathext-custom");
        dir.touch("tool.cmd");
        let joined = std::env::join_paths([&dir.0]).expect("join path");
        let plan = plan_launch("tool", &[], Some(&joined), Some(".CMD"), None, true).expect("plan");
        assert!(plan.raw_cmd_line.is_some());

        let plan = plan_launch("tool", &[], Some(&joined), Some(".EXE"), None, true).expect("plan");
        assert_eq!(plan.program, PathBuf::from("tool"));
        assert!(plan.raw_cmd_line.is_none());
    }

    #[test]
    fn path_qualified_cmd_and_bat_use_cmd_shell() {
        let dir = TempDir::new("qualified");
        let script = dir.touch("shim.cmd");
        let args = vec!["--flag".to_string()];
        let plan = plan_launch(
            &script.to_string_lossy(),
            &args,
            None,
            None,
            Some("C:\\Windows\\System32\\cmd.exe"),
            true,
        )
        .expect("plan");
        assert_eq!(
            plan.program,
            PathBuf::from("C:\\Windows\\System32\\cmd.exe")
        );
        assert_eq!(
            plan.raw_cmd_line.as_deref(),
            Some(format!("/D /S /C \"\"{}\" --flag\"", script.display()).as_str())
        );

        let bat = dir.touch("SHIM.BAT");
        let plan = plan_launch(&bat.to_string_lossy(), &[], None, None, None, true).expect("plan");
        assert_eq!(plan.program, PathBuf::from("cmd.exe"));
        assert!(plan.raw_cmd_line.is_some());
    }

    #[test]
    fn extensionless_qualified_path_resolves_pathext() {
        let dir = TempDir::new("qualified-ext");
        let cmd = dir.touch("server.cmd");
        let base = dir.0.join("server");
        let plan = plan_launch(&base.to_string_lossy(), &[], None, None, None, true).expect("plan");
        let raw = plan.raw_cmd_line.expect("wrapped");
        assert!(raw.contains(&cmd.to_string_lossy().into_owned()), "{raw}");
    }

    #[test]
    fn missing_or_non_batch_commands_spawn_directly() {
        let dir = TempDir::new("missing");
        let joined = std::env::join_paths([&dir.0]).expect("join path");
        let plan = plan_launch("missing", &[], Some(&joined), None, None, true).expect("plan");
        assert_eq!(plan.program, PathBuf::from("missing"));
        assert!(plan.raw_cmd_line.is_none());

        let missing_cmd = dir.0.join("gone.cmd");
        let plan =
            plan_launch(&missing_cmd.to_string_lossy(), &[], None, None, None, true).expect("plan");
        assert_eq!(plan.program, missing_cmd);
        assert!(plan.raw_cmd_line.is_none());

        dir.touch("plain");
        dir.touch("plain.sh");
        let plan = plan_launch("plain", &[], Some(&joined), None, None, true).expect("plan");
        assert_eq!(plan.program, PathBuf::from("plain"));
        assert!(plan.raw_cmd_line.is_none());
    }

    #[test]
    fn quotes_batch_arguments_for_cmd_exe() {
        assert_eq!(quote_bat_arg("plain-arg"), "plain-arg");
        assert_eq!(quote_bat_arg("with space"), r#""with space""#);
        assert_eq!(quote_bat_arg("a&b|c<d>e"), r#""a&b|c<d>e""#);
        assert_eq!(quote_bat_arg("100%PATH%"), r#""100%%cd:~,%PATH%%cd:~,%""#);
        assert_eq!(quote_bat_arg("say \"hi\""), r#""say ""hi""""#);
        assert_eq!(quote_bat_arg("trail\\"), r#""trail\\""#);
        assert_eq!(quote_bat_arg("esc\\\"q"), r#""esc\\""q""#);
        assert_eq!(quote_bat_arg(""), r#""""#);

        let dir = TempDir::new("quoting");
        let script = dir.touch("shim.cmd");
        let line = build_bat_command_line(&script, &["with space".to_string(), "a&b".to_string()])
            .expect("line");
        assert_eq!(
            line,
            format!("\"{}\" \"with space\" \"a&b\"", script.to_string_lossy())
        );
    }

    #[test]
    fn rejects_unsafe_batch_inputs() {
        let script = Path::new("C:\\tools\\shim.cmd");
        assert!(build_bat_command_line(script, &["line\nbreak".to_string()]).is_err());
        assert!(build_bat_command_line(script, &["cr\rhere".to_string()]).is_err());
        assert!(build_bat_command_line(Path::new("C:\\bad%name\\x.cmd"), &[]).is_err());
        assert!(build_bat_command_line(Path::new("C:\\bad^name\\x.cmd"), &[]).is_err());
        assert!(build_bat_command_line(Path::new("C:\\trailing\\"), &[]).is_err());
    }

    #[test]
    fn env_lookup_is_case_insensitive_only_on_windows() {
        let entries = [("Path", "win-path"), ("PATH", "exact-path")];
        assert_eq!(
            find_env(entries.iter().copied(), "PATH", true),
            Some("exact-path")
        );
        assert_eq!(
            find_env(entries.iter().copied(), "path", true),
            Some("win-path")
        );
        assert_eq!(find_env(entries.iter().copied(), "path", false), None);
        assert_eq!(
            find_env(entries.iter().copied(), "PATH", false),
            Some("exact-path")
        );
    }
}

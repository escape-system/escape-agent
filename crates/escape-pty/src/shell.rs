//! Platform shell discovery and default arguments.

use std::path::{Path, PathBuf};

/// Shells that upstream starts with `-l` when no explicit args are supplied.
const LOGIN_SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh", "fish"];

pub(crate) fn resolve(explicit: Option<&str>) -> String {
    if let Some(shell) = explicit.map(str::trim).filter(|shell| !shell.is_empty()) {
        return shell.to_string();
    }
    platform_default()
}

/// Base shell name, splitting both `/` and `\` so Windows paths behave the
/// same on any host.
fn shell_stem(shell: &str) -> String {
    let trimmed = shell.trim();
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let stem = match base.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => base,
    };
    stem.to_ascii_lowercase()
}

/// Arguments used when [`crate::CreatePty::args`] is empty.
pub(crate) fn default_args(shell: &str) -> Vec<String> {
    if LOGIN_SHELLS.contains(&shell_stem(shell).as_str()) {
        vec!["-l".to_string()]
    } else {
        Vec::new()
    }
}

#[cfg(windows)]
fn platform_default() -> String {
    for candidate in ["pwsh", "powershell"] {
        if let Some(path) = which(candidate) {
            return path.to_string_lossy().into_owned();
        }
    }
    std::env::var("COMSPEC")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "cmd.exe".to_string())
}

#[cfg(unix)]
fn platform_default() -> String {
    if let Some(shell) = std::env::var("SHELL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && is_executable(Path::new(value)))
    {
        return shell;
    }
    if let Some(path) = which("bash") {
        return path.to_string_lossy().into_owned();
    }
    "sh".to_string()
}

#[cfg(windows)]
fn which(program: &str) -> Option<PathBuf> {
    let direct = Path::new(program);
    if direct.is_absolute() || direct.components().count() > 1 {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    let pathext = std::env::var_os("PATHEXT").map(|value| value.to_string_lossy().into_owned());
    for directory in std::env::split_paths(&paths) {
        for name in which_candidates(program, pathext.as_deref()) {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Program names to probe in one `PATH` directory: the bare name followed by
/// `PATHEXT` extensions (Windows default when unset).
#[cfg(any(windows, test))]
fn which_candidates(program: &str, pathext: Option<&str>) -> Vec<String> {
    if Path::new(program).extension().is_some() {
        return vec![program.to_owned()];
    }
    let mut names = vec![program.to_owned()];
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
        for extension in [".exe", ".cmd", ".bat", ".com"] {
            extensions.push(extension.to_owned());
        }
    }
    for extension in extensions {
        names.push(format!("{program}{extension}"));
    }
    names
}

#[cfg(unix)]
fn which(program: &str) -> Option<PathBuf> {
    let direct = Path::new(program);
    if direct.is_absolute() || direct.components().count() > 1 {
        return is_executable(direct).then(|| direct.to_path_buf());
    }
    let paths = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&paths) {
        let candidate = directory.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::{default_args, resolve, shell_stem, which_candidates};

    #[test]
    fn login_shells_get_login_flag() {
        assert_eq!(default_args("/bin/bash"), vec!["-l"]);
        assert_eq!(default_args("/bin/sh"), vec!["-l"]);
        assert_eq!(
            default_args("C:\\Program Files\\Git\\bin\\bash.exe"),
            vec!["-l"]
        );
        assert_eq!(default_args("bash.exe"), vec!["-l"]);
        assert!(
            default_args("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe")
                .is_empty()
        );
        assert!(default_args("cmd.exe").is_empty());
        assert!(default_args("pwsh.exe").is_empty());
    }

    #[test]
    fn shell_stem_handles_both_separators_and_extensions() {
        assert_eq!(shell_stem("/bin/zsh"), "zsh");
        assert_eq!(shell_stem("C:\\Program Files\\Git\\bin\\bash.exe"), "bash");
        assert_eq!(shell_stem("cmd.exe"), "cmd");
        assert_eq!(shell_stem("  powershell  "), "powershell");
        assert_eq!(shell_stem(".profile"), ".profile");
    }

    #[test]
    fn which_candidates_honor_pathext_and_defaults() {
        assert_eq!(
            which_candidates("pwsh", Some(".EXE;.CMD")),
            vec!["pwsh", "pwsh.EXE", "pwsh.CMD"]
        );
        assert_eq!(
            which_candidates("node", None),
            vec!["node", "node.exe", "node.cmd", "node.bat", "node.com"]
        );
        assert_eq!(which_candidates("git.exe", Some(".EXE")), vec!["git.exe"]);
    }

    #[test]
    fn explicit_shell_wins() {
        assert_eq!(resolve(Some("/bin/sh")), "/bin/sh");
        assert!(!resolve(None).is_empty());
    }
}

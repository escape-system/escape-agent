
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

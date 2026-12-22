//! Default data paths and generated credentials.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use base64::Engine;
use escape_types::random;

/// Resolve the default data directory from an injectable environment lookup.
///
/// Order (frozen contract, `docs/35-windows-compatibility.md`):
/// `ESCAPE_DATA_DIR` → `XDG_DATA_HOME/escape-agent` →
/// `HOME/.local/share/escape-agent` → (Windows) `LOCALAPPDATA/escape-agent` →
/// `USERPROFILE/.local/share/escape-agent` → `<temp>/escape-agent`.
///
/// `windows` carries `cfg!(windows)` in production so unit tests can verify
/// the Windows ordering (and Linux behavior) on any host.
#[must_use]
pub(crate) fn data_dir_with<F>(get: F, temp: &Path, windows: bool) -> PathBuf
where
    F: Fn(&str) -> Option<OsString>,
{
    let value = |key: &str| get(key).filter(|value| !value.is_empty());
    if let Some(dir) = value("ESCAPE_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = value("XDG_DATA_HOME") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if let Some(home) = value("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("escape-agent");
    }
    if windows && let Some(dir) = value("LOCALAPPDATA") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if windows && let Some(profile) = value("USERPROFILE") {
        return PathBuf::from(profile)
            .join(".local")
            .join("share")
            .join("escape-agent");
    }
    temp.join("escape-agent")
}

pub(crate) fn default_db_path() -> PathBuf {
    data_dir_with(
        |key| std::env::var_os(key),
        &std::env::temp_dir(),
        cfg!(windows),
    )
    .join("escape.db")
}

/// Discover `web/dist` relative to the running binary when neither
/// `--web-dist`, `ESCAPE_WEB_DIST`, nor `./web/dist` in `current_dir()` is present.
pub(crate) fn discover_web_dist() -> Option<PathBuf> {
    if std::env::var_os("ESCAPE_WEB_DIST").is_some() {
        return None;
    }
    if let Ok(cwd) = std::env::current_dir() {
        let local = cwd.join("web").join("dist");
        if local.is_dir() {
            return Some(local);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let mut ancestor = exe.parent();
    for _ in 0..4 {
        let dir = ancestor?;
        let candidate = dir.join("web").join("dist");
        if candidate.join("index.html").is_file() {
            return Some(candidate);
        }
        ancestor = dir.parent();
    }
    None
}

pub(crate) fn random_password() -> String {
    let mut bytes = [0_u8; 32];
    random::fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Locate an executable `ripwire` binary using the same search order as
/// `escape-tools` (`RIPWIRE_PATH`, managed install path, `$HOME/.local/bin`,
/// then `PATH`).
#[must_use]
pub(crate) fn find_ripwire_binary() -> Option<PathBuf> {
    let ripwire_path = std::env::var_os("RIPWIRE_PATH");
    let managed = escape_tools::code_map::managed_ripwire_path();
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            if cfg!(windows) {
                std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())
            } else {
                None
            }
        });
    let path_var = std::env::var_os("PATH");
    let pathext = if cfg!(windows) {
        std::env::var_os("PATHEXT").map(|value| value.to_string_lossy().into_owned())
    } else {
        None
    };
    find_ripwire_binary_in(
        ripwire_path.as_deref(),
        Some(managed.as_path()),
        home.as_deref(),
        path_var.as_deref(),
        pathext.as_deref(),
        cfg!(windows),
    )
}

fn find_ripwire_binary_in(
    ripwire_path: Option<&std::ffi::OsStr>,
    managed_path: Option<&Path>,
    home: Option<&std::ffi::OsStr>,
    path_var: Option<&std::ffi::OsStr>,
    pathext: Option<&str>,
    windows: bool,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(custom) = ripwire_path.filter(|p| !p.is_empty()) {
        candidates.push(PathBuf::from(custom));
    }
    if let Some(managed) = managed_path {
        candidates.push(managed.to_path_buf());
    }
    if let Some(home) = home.filter(|h| !h.is_empty()) {
        push_ripwire_names(
            &PathBuf::from(home).join(".local").join("bin"),
            pathext,
            windows,
            &mut candidates,
        );
    }
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var) {
            if !dir.as_os_str().is_empty() {
                push_ripwire_names(&dir, pathext, windows, &mut candidates);
            }
        }
    }
    candidates
        .into_iter()
        .find(|candidate| escape_tools::code_map::is_executable_file(candidate))
}

fn push_ripwire_names(
    dir: &Path,
    pathext: Option<&str>,
    windows: bool,
    candidates: &mut Vec<PathBuf>,
) {
    if !windows {
        candidates.push(dir.join("ripwire"));
        return;
    }
    let mut extensions: Vec<String> = pathext
        .unwrap_or("")
        .split(';')
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(|ext| {
            if ext.starts_with('.') {
                ext.to_owned()
            } else {
                format!(".{ext}")
            }
        })
        .collect();
    if extensions.is_empty() {
        for ext in [".COM", ".EXE", ".BAT", ".CMD"] {
            extensions.push(ext.to_owned());
        }
    }
    for ext in extensions {
        candidates.push(dir.join(format!("ripwire{ext}")));
    }
    candidates.push(dir.join("ripwire"));
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::data_dir_with;

    fn resolve(pairs: &[(&str, &str)], windows: bool) -> PathBuf {
        let map: HashMap<String, OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
            .collect();
        data_dir_with(
            |key| map.get(key).cloned(),
            Path::new("fallback-temp"),
            windows,
        )
    }

    #[test]
    fn data_dir_unix_order_keeps_linux_behavior() {
        assert_eq!(
            resolve(
                &[
                    ("ESCAPE_DATA_DIR", "/explicit"),
                    ("XDG_DATA_HOME", "/xdg"),
                    ("HOME", "/home/u"),
                ],
                false
            ),
            PathBuf::from("/explicit")
        );
        assert_eq!(
            resolve(&[("XDG_DATA_HOME", "/xdg"), ("HOME", "/home/u")], false),
            PathBuf::from("/xdg").join("escape-agent")
        );
        assert_eq!(
            resolve(&[("HOME", "/home/u")], false),
            PathBuf::from("/home/u")
                .join(".local")
                .join("share")
                .join("escape-agent")
        );
        // Empty values are unset; Windows-only variables are ignored on unix.
        assert_eq!(
            resolve(
                &[
                    ("ESCAPE_DATA_DIR", ""),
                    ("XDG_DATA_HOME", ""),
                    ("HOME", ""),
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                ],
                false
            ),
            Path::new("fallback-temp").join("escape-agent")
        );
    }

    #[test]
    fn data_dir_windows_order_puts_localappdata_before_userprofile() {
        // ESCAPE_DATA_DIR → XDG_DATA_HOME → HOME → LOCALAPPDATA → USERPROFILE → temp
        assert_eq!(
            resolve(
                &[
                    ("ESCAPE_DATA_DIR", "/explicit"),
                    ("XDG_DATA_HOME", "/xdg"),
                    ("HOME", "/home"),
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/explicit")
        );
        assert_eq!(
            resolve(
                &[
                    ("XDG_DATA_HOME", "/xdg"),
                    ("HOME", "/home"),
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/xdg").join("escape-agent")
        );
        // HOME stays ahead of LOCALAPPDATA on Windows (tempdir isolation).
        assert_eq!(
            resolve(
                &[
                    ("HOME", "/home"),
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/home")
                .join(".local")
                .join("share")
                .join("escape-agent")
        );
        // LOCALAPPDATA must not be shadowed by USERPROFILE when HOME is unset.
        assert_eq!(
            resolve(
                &[("LOCALAPPDATA", "/local"), ("USERPROFILE", "/profile")],
                true
            ),
            PathBuf::from("/local").join("escape-agent")
        );
        assert_eq!(
            resolve(&[("USERPROFILE", "/profile")], true),
            PathBuf::from("/profile")
                .join(".local")
                .join("share")
                .join("escape-agent")
        );
        assert_eq!(
            resolve(&[], true),
            Path::new("fallback-temp").join("escape-agent")
        );
    }

    #[cfg(unix)]
    #[test]
    fn find_ripwire_binary_in_checks_order_and_executability() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let non_exec = dir.path().join("non-exec");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let path_bin = bin_dir.join("ripwire");
        std::fs::write(&path_bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let found = super::find_ripwire_binary_in(
            Some(non_exec.as_os_str()),
            None,
            None,
            Some(bin_dir.as_os_str()),
            None,
            false,
        );
        assert_eq!(found, Some(path_bin));
    }
}

//! Configuration source discovery.
//!
//! Sources are collected here and loaded in the deterministic low → high
//! priority order documented in `docs/14-config-permissions.md`:
//! global directory, `ESCAPE_CONFIG`, ancestor files, project `.escape-agent`
//! directories, inline content, then the managed system directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(crate) const NAMES: [&str; 2] = ["escape.json", "escape.jsonc"];

#[derive(Debug, Clone)]
pub(crate) struct Discovery {
    /// Global configuration directory resolved by [`config_dir_with`]
    /// (`ESCAPE_CONFIG_DIR`, `XDG_CONFIG_HOME`, Windows `APPDATA`, `HOME`,
    /// Windows `USERPROFILE`, then `.escape-agent`). Always loaded.
    pub global: PathBuf,
    /// Platform managed directory, loaded last when present.
    pub system: PathBuf,
    pub system_present: bool,
    pub explicit: Option<PathBuf>,
    /// Ancestor `escape.json(c)` files, outermost first.
    pub direct: Vec<PathBuf>,
    /// Ancestor `.escape-agent` directories, outermost first, existing only.
    pub project: Vec<PathBuf>,
    pub content: Option<String>,
    pub home: PathBuf,
    pub location: PathBuf,
}

/// Environment accessor used for discovery and substitution.
#[derive(Debug, Clone)]
pub(crate) struct Env {
    map: HashMap<String, String>,
}

impl Env {
    pub(crate) fn new<S: std::hash::BuildHasher>(map: &HashMap<String, String, S>) -> Self {
        Self {
            map: map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<String> {
        self.map
            .get(key)
            .filter(|value| !value.is_empty())
            .cloned()
            .or_else(|| std::env::var(key).ok().filter(|value| !value.is_empty()))
    }
}

#[must_use]
pub(crate) fn discover(location: &Path, env: &Env) -> Discovery {
    let location = absolute(location);
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .map_or_else(PathBuf::new, PathBuf::from);
    let global = config_dir_with(|key| env.get(key), cfg!(windows));
    let system = system_directory(env);
    let system_present = system.is_dir();

    let explicit = env.get("ESCAPE_CONFIG").map(|value| {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            path
        } else {
            location.join(path)
        }
    });
    let content = env.get("ESCAPE_CONFIG_CONTENT");

    let walk = !is_under(&location, &global) && !is_under(&location, &system);
    let mut direct = Vec::new();
    let mut project = Vec::new();
    if walk {
        let ancestors = ancestors(&location);
        // Outermost first; inside one directory `escape.jsonc` loads after
        // `escape.json`, so it wins.
        for directory in ancestors.iter().rev() {
            if same_path(directory, &global) || same_path(directory, &system) {
                continue;
            }
            for name in NAMES {
                let candidate = directory.join(name);
                if candidate.is_file() {
                    direct.push(candidate);
                }
            }
            let candidate = directory.join(".escape-agent");
            if candidate.is_dir() {
                project.push(candidate);
            }
        }
    }

    Discovery {
        global,
        system,
        system_present,
        explicit,
        direct,
        project,
        content,
        home,
        location,
    }
}

/// Resolve the global configuration directory from an environment lookup.
///
/// Order (frozen contract, `docs/35-windows-compatibility.md`):
/// `ESCAPE_CONFIG_DIR` → `XDG_CONFIG_HOME/escape-agent` → (Windows)
/// `APPDATA/escape-agent` → `HOME/.config/escape-agent` →
/// `USERPROFILE/.config/escape-agent` → `.escape-agent`.
///
/// `windows` carries `cfg!(windows)` in production. Keeping it an argument
/// lets unit tests verify the Windows ordering on any host without mutating
/// the process environment.
#[must_use]
pub(crate) fn config_dir_with<F>(get: F, windows: bool) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    let value = |key: &str| get(key).filter(|value| !value.is_empty());
    if let Some(dir) = value("ESCAPE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = value("XDG_CONFIG_HOME") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if windows && let Some(dir) = value("APPDATA") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if let Some(home) = value("HOME") {
        return PathBuf::from(home).join(".config").join("escape-agent");
    }
    if windows && let Some(profile) = value("USERPROFILE") {
        return PathBuf::from(profile).join(".config").join("escape-agent");
    }
    PathBuf::from(".escape-agent")
}

/// Platform managed configuration directory.
#[must_use]
pub(crate) fn system_directory(env: &Env) -> PathBuf {
    system_directory_with(|key| env.get(key), cfg!(windows))
}

/// Pure managed-system directory resolver (`%ProgramData%\escape-agent` on
/// Windows, `/Library/Application Support/escape-agent` on macOS,
/// `/etc/escape-agent` elsewhere).
#[must_use]
pub(crate) fn system_directory_with<F>(get: F, windows: bool) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    if windows {
        let value = |key: &str| get(key).filter(|value| !value.is_empty());
        return value("ProgramData")
            .or_else(|| value("PROGRAMDATA"))
            .map_or_else(|| PathBuf::from("C:\\ProgramData"), PathBuf::from)
            .join("escape-agent");
    }
    if cfg!(target_os = "macos") {
        return PathBuf::from("/Library/Application Support/escape-agent");
    }
    PathBuf::from("/etc/escape-agent")
}

/// `path` and its ancestors, innermost first.
pub(crate) fn ancestors(path: &Path) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let mut current = Some(path.to_path_buf());
    while let Some(directory) = current {
        result.push(directory.clone());
        current = directory.parent().map(Path::to_path_buf);
    }
    result
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    }
}

/// Stable comparison key: absolute, `/`-separated, verbatim prefix stripped,
/// and lowercased on Windows. Lexical only: resolving symlinks would perform
/// filesystem (and, for UNC paths, network) access during discovery.
#[must_use]
pub(crate) fn path_key(path: &Path) -> String {
    let absolute = absolute_fallback(path);
    let mut text = absolute.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = text.strip_prefix("//?/") {
        text = stripped.to_owned();
    }
    if cfg!(windows) {
        text.make_ascii_lowercase();
    }
    text
}

fn absolute_fallback(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[must_use]
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    path_key(left) == path_key(right)
}

#[must_use]
pub(crate) fn is_under(path: &Path, root: &Path) -> bool {
    let path = path_key(path);
    let root = path_key(root);
    if path == root {
        return true;
    }
    let trimmed = root.trim_end_matches('/');
    if trimmed.is_empty() {
        return path.starts_with('/');
    }
    path.starts_with(&format!("{trimmed}/"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};

    use super::{Env, config_dir_with, discover, is_under, system_directory_with};

    fn resolve_config_dir(pairs: &[(&str, &str)], windows: bool) -> PathBuf {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        config_dir_with(|key| map.get(key).cloned(), windows)
    }

    #[test]
    fn config_dir_unix_order_keeps_linux_behavior() {
        assert_eq!(
            resolve_config_dir(
                &[
                    ("ESCAPE_CONFIG_DIR", "/explicit"),
                    ("XDG_CONFIG_HOME", "/xdg"),
                    ("HOME", "/home/u"),
                ],
                false
            ),
            PathBuf::from("/explicit")
        );
        assert_eq!(
            resolve_config_dir(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")], false),
            PathBuf::from("/xdg").join("escape-agent")
        );
        assert_eq!(
            resolve_config_dir(&[("HOME", "/home/u")], false),
            PathBuf::from("/home/u")
                .join(".config")
                .join("escape-agent")
        );
        assert_eq!(
            resolve_config_dir(&[], false),
            PathBuf::from(".escape-agent")
        );
        // Empty values are treated as unset.
        assert_eq!(
            resolve_config_dir(&[("ESCAPE_CONFIG_DIR", ""), ("XDG_CONFIG_HOME", "")], false),
            PathBuf::from(".escape-agent")
        );
        // APPDATA/USERPROFILE are Windows fallbacks, not unix sources.
        assert_eq!(
            resolve_config_dir(
                &[("APPDATA", "/roaming"), ("USERPROFILE", "/profile")],
                false
            ),
            PathBuf::from(".escape-agent")
        );
    }

    #[test]
    fn config_dir_windows_order_matches_frozen_contract() {
        // ESCAPE_CONFIG_DIR → XDG_CONFIG_HOME → APPDATA → HOME → USERPROFILE → .escape-agent
        assert_eq!(
            resolve_config_dir(
                &[
                    ("ESCAPE_CONFIG_DIR", "/explicit"),
                    ("XDG_CONFIG_HOME", "/xdg"),
                    ("APPDATA", "/roaming"),
                    ("HOME", "/home"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/explicit")
        );
        assert_eq!(
            resolve_config_dir(
                &[
                    ("XDG_CONFIG_HOME", "/xdg"),
                    ("APPDATA", "/roaming"),
                    ("HOME", "/home"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/xdg").join("escape-agent")
        );
        assert_eq!(
            resolve_config_dir(
                &[
                    ("APPDATA", "/roaming"),
                    ("HOME", "/home"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/roaming").join("escape-agent")
        );
        // HOME stays ahead of USERPROFILE on Windows (tempdir isolation).
        assert_eq!(
            resolve_config_dir(&[("HOME", "/home"), ("USERPROFILE", "/profile")], true),
            PathBuf::from("/home").join(".config").join("escape-agent")
        );
        assert_eq!(
            resolve_config_dir(&[("USERPROFILE", "/profile")], true),
            PathBuf::from("/profile")
                .join(".config")
                .join("escape-agent")
        );
        assert_eq!(
            resolve_config_dir(&[], true),
            PathBuf::from(".escape-agent")
        );
    }

    #[test]
    fn discover_reads_escape_config_dir_from_load_env() {
        let temp = tempfile::tempdir().expect("temp dir");
        let location = temp.path().join("project");
        let custom = temp.path().join("custom-config");
        std::fs::create_dir_all(&location).expect("project");
        std::fs::create_dir_all(&custom).expect("custom config dir");
        let mut map = HashMap::new();
        map.insert(
            "ESCAPE_CONFIG_DIR".to_owned(),
            custom.to_string_lossy().into_owned(),
        );
        map.insert(
            "XDG_CONFIG_HOME".to_owned(),
            temp.path().join("xdg").to_string_lossy().into_owned(),
        );
        map.insert(
            "HOME".to_owned(),
            temp.path().join("home").to_string_lossy().into_owned(),
        );
        map.insert(
            "ProgramData".to_owned(),
            temp.path()
                .join("programdata")
                .to_string_lossy()
                .into_owned(),
        );
        let env = Env::new(&map);
        let discovery = discover(&location, &env);
        assert_eq!(discovery.global, custom);
    }

    #[test]
    fn system_directory_windows_uses_program_data() {
        let env: HashMap<String, String> =
            [("ProgramData".to_owned(), "C:\\ProgramData".to_owned())]
                .into_iter()
                .collect();
        assert_eq!(
            system_directory_with(|key| env.get(key).cloned(), true),
            PathBuf::from("C:\\ProgramData").join("escape-agent")
        );
        let upper: HashMap<String, String> =
            [("PROGRAMDATA".to_owned(), "D:\\ProgramData".to_owned())]
                .into_iter()
                .collect();
        assert_eq!(
            system_directory_with(|key| upper.get(key).cloned(), true),
            PathBuf::from("D:\\ProgramData").join("escape-agent")
        );
        assert_eq!(
            system_directory_with(|_| None, true),
            PathBuf::from("C:\\ProgramData").join("escape-agent")
        );
        if !cfg!(target_os = "macos") {
            assert_eq!(
                system_directory_with(|_| None, false),
                PathBuf::from("/etc/escape-agent")
            );
        }
    }

    #[test]
    fn handles_drive_letters_and_unc_paths() {
        #[cfg(windows)]
        {
            assert!(is_under(
                Path::new("C:\\work\\project\\src"),
                Path::new("c:/work/project")
            ));
            assert!(!is_under(
                Path::new("D:\\work\\project"),
                Path::new("C:\\work\\project")
            ));
            assert!(is_under(
                Path::new("\\\\server\\share\\dir\\file"),
                Path::new("\\\\server\\share")
            ));
            assert!(!is_under(
                Path::new("\\\\server\\other\\file"),
                Path::new("\\\\server\\share")
            ));
        }
        #[cfg(not(windows))]
        {
            assert!(is_under(Path::new("/a/b/c"), Path::new("/a/b")));
            assert!(!is_under(Path::new("/a/bc"), Path::new("/a/b")));
        }
    }
}

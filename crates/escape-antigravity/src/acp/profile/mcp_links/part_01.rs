use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

const MCP_SERVER_READY_STATUSES: &[&str] = &[
    "MCP_SERVER_STATUS_READY",
    "MCP_SERVER_STATUS_ERROR",
    "MCP_SERVER_STATUS_DISABLED_BY_ADMIN",
];
const ANTIGRAVITY_PLUGIN_MANIFEST_PATHS: &[&[&str]] = &[
    &[".antigravity-plugin", "plugin.json"],
    &["plugin.json"],
    &[".claude-plugin", "plugin.json"],
    &[".gemini-plugin", "plugin.json"],
];

pub(super) fn link_user_gemini_config(profile_dir: &Path, user_home: &Path) {
    let user_gemini = user_home.join(".gemini");
    let dir_links = [
        (
            profile_dir.join("config").join("skills"),
            user_gemini.join("config").join("skills"),
        ),
        (
            profile_dir.join("antigravity-cli").join("skills"),
            user_gemini.join("antigravity-cli").join("skills"),
        ),
    ];
    let file_links = [
        (profile_dir.join("AGENTS.md"), user_gemini.join("AGENTS.md")),
        (profile_dir.join("GEMINI.md"), user_gemini.join("GEMINI.md")),
        (
            profile_dir.join("config").join("skills.json"),
            user_gemini.join("config").join("skills.json"),
        ),
        (
            profile_dir.join("config").join("mcp_config.json"),
            user_gemini.join("config").join("mcp_config.json"),
        ),
    ];

    for (link, target) in dir_links {
        sync_link(&link, &target, true);
    }
    for (link, target) in file_links {
        sync_link(&link, &target, false);
    }
}

/// Platform operations used to materialize a profile config entry.
trait LinkOps {
    fn create_file(&self, target: &Path, link: &Path) -> io::Result<()>;
    fn create_dir(&self, target: &Path, link: &Path) -> io::Result<()>;
    /// True when non-symlink entries at the link path are managed copies that may
    /// be refreshed or removed when the user config changes.
    fn manages_copies(&self) -> bool {
        false
    }
}

struct PlatformLinkOps;

impl LinkOps for PlatformLinkOps {
    fn create_file(&self, target: &Path, link: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(not(unix))]
        {
            // Windows file symlinks require admin/Developer Mode; copy instead.
            std::fs::copy(target, link).map(|_| ())
        }
    }

    fn create_dir(&self, target: &Path, link: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
        #[cfg(windows)]
        {
            create_windows_dir_link(target, link)
        }
        #[cfg(not(any(unix, windows)))]
        {
            copy_tree_force(target, link)
        }
    }

    fn manages_copies(&self) -> bool {
        cfg!(windows)
    }
}

#[cfg(windows)]
fn create_windows_dir_link(target: &Path, link: &Path) -> io::Result<()> {
    let symlink_error = match std::os::windows::fs::symlink_dir(target, link) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    match create_windows_junction(target, link) {
        Ok(()) => Ok(()),
        Err(junction_error) => copy_tree_force(target, link).map_err(|copy_error| {
            io::Error::other(format!(
                "directory symlink failed ({symlink_error}); junction failed \
                 ({junction_error}); recursive copy failed ({copy_error})"
            ))
        }),
    }
}

/// Creates an NTFS directory junction (`mklink /J`, no admin rights required) with
/// a hidden console window.
#[cfg(windows)]
fn create_windows_junction(target: &Path, link: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "cmd mklink /J exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn sync_link(link: &Path, target: &Path, is_dir: bool) {
    sync_link_with(link, target, is_dir, &PlatformLinkOps);
}

fn sync_link_with(link: &Path, target: &Path, is_dir: bool, ops: &dyn LinkOps) {
    let link_meta = std::fs::symlink_metadata(link).ok();
    let existing_link = std::fs::read_link(link).ok();

    if !target.exists() {
        // Target removed: remove a stale link or (on Windows / copy strategies) a managed copy.
        if let Some(meta) = link_meta {
            let is_link = existing_link.is_some() || meta.file_type().is_symlink();
            if (is_link || ops.manages_copies())
                && let Err(error) = remove_entry_force(link)
            {
                tracing::warn!(
                    link = %link.display(),
                    target = %target.display(),
                    %error,
                    "could not remove stale Antigravity user config entry"
                );
            }
        }
        return;
    }

    if let Some(existing) = &existing_link {
        let resolved = link
            .parent()
            .map_or_else(|| existing.clone(), |parent| parent.join(existing));
        if same_target(&resolved, target) {
            return;
        }
        if let Err(error) = remove_entry_force(link) {
            tracing::warn!(
                link = %link.display(),
                target = %target.display(),
                %error,
                "could not replace Antigravity user config link"
            );
            return;
        }
    } else if let Some(meta) = link_meta {
        let up_to_date_copy = if is_dir {
            meta.is_dir() && trees_equal(target, link)
        } else {
            meta.is_file() && files_equal(target, link)
        };
        if up_to_date_copy {
            return;
        }
        if meta.is_file() && meta.len() > 0 && !ops.manages_copies() {
            // Preserve pre-existing real files on Unix where copies are never created.
            tracing::warn!(
                link = %link.display(),
                target = %target.display(),
                "existing file at Antigravity config link path is not a symlink; leaving it untouched"
            );
            return;
        }
        if let Err(error) = remove_entry_force(link) {
            tracing::warn!(
                link = %link.display(),
                target = %target.display(),
                %error,
                "could not clear stale Antigravity user config entry"
            );
            return;
        }
    }

    if let Some(parent) = link.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            link = %link.display(),
            %error,
            "could not create parent directory for Antigravity config link"
        );
        return;
    }
    let result = if is_dir {
        ops.create_dir(target, link)
    } else {
        ops.create_file(target, link)
    };
    if let Err(error) = result {
        tracing::warn!(
            link = %link.display(),
            target = %target.display(),
            %error,
            "could not link Antigravity user config"
        );
    }
}

fn normalize_link_target(path: &Path) -> PathBuf {
    if cfg!(windows) {
        let text = path.to_string_lossy();
        if let Some(rest) = text
            .strip_prefix(r"\\?\")
            .or_else(|| text.strip_prefix(r"\??\"))
        {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    } else {
        a == b
    }
}

fn same_target(resolved: &Path, target: &Path) -> bool {
    let resolved = normalize_link_target(resolved);
    let target_norm = normalize_link_target(target);
    if paths_equal(&resolved, &target_norm) {
        return true;
    }
    match (
        std::fs::canonicalize(&resolved).map(|path| normalize_link_target(&path)),
        std::fs::canonicalize(&target_norm).map(|path| normalize_link_target(&path)),
    ) {
        (Ok(left), Ok(right)) => paths_equal(&left, &right),
        _ => false,
    }
}

fn files_equal(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !meta_a.is_file() || !meta_b.is_file() || meta_a.len() != meta_b.len() {
        return false;
    }
    std::fs::read(a)
        .ok()
        .zip(std::fs::read(b).ok())
        .is_some_and(|(left, right)| left == right)
}

fn trees_equal(a: &Path, b: &Path) -> bool {
    let (Ok(meta_a), Ok(meta_b)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b))
    else {
        return false;
    };
    if meta_a.is_dir() != meta_b.is_dir() || meta_a.is_file() != meta_b.is_file() {
        return false;
    }
    if meta_a.is_file() {
        return files_equal(a, b);
    }
    if !meta_a.is_dir() {
        return false;
    }
    let (Ok(entries_a), Ok(entries_b)) = (std::fs::read_dir(a), std::fs::read_dir(b)) else {
        return false;
    };
    let collect = |entries: std::fs::ReadDir| -> Option<BTreeMap<String, PathBuf>> {
        let mut map = BTreeMap::new();
        for entry in entries {
            let entry = entry.ok()?;
            map.insert(
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            );
        }
        Some(map)
    };
    let (Some(map_a), Some(map_b)) = (collect(entries_a), collect(entries_b)) else {
        return false;
    };
    if map_a.len() != map_b.len() {
        return false;
    }
    map_a.iter().all(|(name, path_a)| {
        map_b
            .get(name)
            .is_some_and(|path_b| trees_equal(path_a, path_b))
    })
}

fn remove_entry_force(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if meta.file_type().is_symlink_dir() {
            return std::fs::remove_dir(path);
        }
    }
    if meta.file_type().is_symlink() {
        return std::fs::remove_file(path);
    }
    if meta.is_dir() {
        if std::fs::read_link(path).is_ok() {
            // Windows directory junction reported as a plain directory.
            return std::fs::remove_dir(path);
        }
        return std::fs::remove_dir_all(path);
    }
    std::fs::remove_file(path)
}

/// Recursively copies `source` over `dest` (Windows last-resort link fallback and
/// copy-strategy tests).
#[cfg_attr(not(windows), allow(dead_code))]
fn copy_tree_force(source: &Path, dest: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(dest).is_ok() {
        remove_entry_force(dest)?;
    }
    copy_tree_contents(source, dest, 0)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn copy_tree_contents(source: &Path, dest: &Path, depth: usize) -> io::Result<()> {
    if depth > 32 {
        return Err(io::Error::other("directory copy exceeded nesting limit"));
    }
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&from)?;
        if meta.file_type().is_symlink() {
            if from.is_file() {
                std::fs::copy(&from, &to)?;
            } else if from.is_dir() {
                tracing::warn!(
                    path = %from.display(),
                    "skipping directory symlink while copying Antigravity profile config"
                );
            }
            continue;
        }
        if meta.is_dir() {
            copy_tree_contents(&from, &to, depth + 1)?;
        } else if meta.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Reads MCP server names already enabled in the isolated profile (`mcp_config.json` and plugins),
/// matching `GetMcpServerStates` naming (`<name>` or `<plugin>_<name>`) so duplicate injections
/// can be filtered out (`<name>_<hash>`).
#[must_use]
pub fn read_profile_mcp_names(profile_dir: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let config_dir = profile_dir.join("config");
    names.extend(read_enabled_mcp_file(&config_dir.join("mcp_config.json")));

    let plugins_dir = config_dir.join("plugins");
    let Ok(entries) = std::fs::read_dir(&plugins_dir) else {
        return names;
    };
    let plugin_prefs = read_plugin_preferences(&config_dir.join("config.json"));
    let mut plugin_names: Vec<String> = entries
        .filter_map(std::result::Result::ok)
        .filter_map(|e| e.file_name().to_str().map(ToOwned::to_owned))
        .collect();
    plugin_names.sort();
    for plugin in plugin_names {
        let pref = plugin_prefs.get(&plugin).copied();
        let entry_dir = plugins_dir.join(&plugin);
        if !is_plugin_loaded(&entry_dir, pref) {
            continue;
        }
        for srv in read_enabled_mcp_file(&entry_dir.join("mcp_config.json")) {
            names.insert(format!("{plugin}_{srv}"));
        }
    }
    names
}

fn read_enabled_mcp_file(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(servers) = val.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .iter()
        .filter(|(_, cfg)| cfg.get("disabled").and_then(Value::as_bool) != Some(true))
        .map(|(name, _)| name.clone())
        .collect()
}

fn read_plugin_preferences(config_json: &Path) -> BTreeMap<String, bool> {
    let Ok(text) = std::fs::read_to_string(config_json) else {
        return BTreeMap::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    let Some(plugins) = val.get("plugins").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    plugins
        .iter()
        .filter_map(|(name, entry)| {
            entry
                .get("enabled")
                .and_then(Value::as_bool)
                .map(|b| (name.clone(), b))
        })
        .collect()
}

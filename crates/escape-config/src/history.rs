//! Rolling snapshot backups for config edits and one-click rollback.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

const MAX_HISTORY_ENTRIES: usize = 30;
const HISTORY_DIR: &str = ".history";

/// Summary entry describing one saved config backup snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryEntry {
    pub id: String,
    pub revision: u64,
    pub created_at: i64,
    pub size_bytes: u64,
    pub reason: String,
}

fn history_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(HISTORY_DIR)
}

fn now_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}

/// Save the previous contents of the global config file before overwriting it.
pub fn save_backup(
    config_dir: &Path,
    revision: u64,
    reason: &str,
    content: &str,
) -> std::io::Result<ConfigHistoryEntry> {
    let dir = history_dir(config_dir);
    std::fs::create_dir_all(&dir)?;
    let ts = now_ms();
    let safe_reason: String = reason
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let id = format!("rev-{revision}-{ts}-{safe_reason}.jsonc");
    let path = dir.join(&id);
    std::fs::write(&path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    prune_backups(&dir);
    Ok(ConfigHistoryEntry {
        id,
        revision,
        created_at: ts,
        size_bytes: content.len() as u64,
        reason: safe_reason,
    })
}

/// List saved backups, newest first.
#[must_use]
pub fn list_backups(config_dir: &Path) -> Vec<ConfigHistoryEntry> {
    let dir = history_dir(config_dir);
    let Ok(read) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if !Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonc"))
        {
            continue;
        }
        let Ok(meta) = item.metadata() else {
            continue;
        };
        let (revision, created_at, reason) = parse_backup_name(&name);
        entries.push(ConfigHistoryEntry {
            id: name,
            revision,
            created_at,
            size_bytes: meta.len(),
            reason,
        });
    }
    entries.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    entries
}

/// Read the raw text of a backup entry (rejecting path traversal).
pub fn read_backup(config_dir: &Path, id: &str) -> std::io::Result<String> {
    if id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || !Path::new(id)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonc"))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid history snapshot id",
        ));
    }
    std::fs::read_to_string(history_dir(config_dir).join(id))
}

fn parse_backup_name(name: &str) -> (u64, i64, String) {
    let stem = name.strip_suffix(".jsonc").unwrap_or(name);
    let mut parts = stem.splitn(4, '-');
    let _prefix = parts.next();
    let rev = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let ts = parts
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let reason = parts.next().unwrap_or("backup").to_owned();
    (rev, ts, reason)
}

fn prune_backups(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(i64, String, PathBuf)> = read
        .flatten()
        .filter_map(|item| {
            let name = item.file_name().to_string_lossy().into_owned();
            if !Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonc"))
            {
                return None;
            }
            let (_, ts, _) = parse_backup_name(&name);
            Some((ts, name, item.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, path) in files.into_iter().skip(MAX_HISTORY_ENTRIES) {
        let _ = std::fs::remove_file(path);
    }
}

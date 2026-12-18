//! Non-destructive one-time migration helper from legacy `~/.config/opencode/`
//! into `~/.config/escape-agent/`.
//!
//! Originals are never modified or deleted. Secret files preserve restricted
//! file permissions (`0600` on Unix).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::discovery::Env;
use crate::history;
use crate::jsonc::parse_jsonc;
use crate::schema::SCHEMA_URL;

const COPY_FILES: &[&str] = &[
    "antigravity-accounts.json",
    "antigravity-models.json",
    "antigravity-signature-cache.json",
    "antigravity.json",
    "antigravity.jsonc",
    "service.json",
];

/// Summary of legacy opencode config files available for import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyStatus {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub files: Vec<String>,
}

/// Result of running a non-destructive legacy import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationReport {
    pub source_dir: String,
    pub target_dir: String,
    pub copied_files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migrated_config: Option<String>,
    pub skipped_files: Vec<String>,
    pub warnings: Vec<String>,
}

/// Locate legacy `~/.config/opencode` (or `$XDG_CONFIG_HOME/opencode`).
#[must_use]
pub fn legacy_dir<S: std::hash::BuildHasher>(
    env_map: &HashMap<String, String, S>,
) -> Option<PathBuf> {
    let env = Env::new(env_map);
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .map(PathBuf::from)?;
    let config_home = env
        .get("XDG_CONFIG_HOME")
        .map_or_else(|| home.join(".config"), PathBuf::from);
    let candidate = config_home.join("opencode");
    candidate.is_dir().then_some(candidate)
}

/// Inspect whether legacy config artifacts exist for one-time import.
#[must_use]
pub fn inspect_legacy<S: std::hash::BuildHasher>(
    env_map: &HashMap<String, String, S>,
) -> LegacyStatus {
    let Some(dir) = legacy_dir(env_map) else {
        return LegacyStatus {
            available: false,
            path: None,
            files: Vec::new(),
        };
    };
    let mut files = Vec::new();
    for name in ["opencode.jsonc", "opencode.json"]
        .into_iter()
        .chain(COPY_FILES.iter().copied())
    {
        if dir.join(name).is_file() {
            files.push(name.to_owned());
        }
    }
    LegacyStatus {
        available: !files.is_empty(),
        path: Some(dir.to_string_lossy().into_owned()),
        files,
    }
}

/// Safely copy legacy state and convert `opencode.json(c)` into `escape.jsonc`.
pub fn migrate_legacy<S: std::hash::BuildHasher>(
    env_map: &HashMap<String, String, S>,
    target_dir: &Path,
    overwrite_config: bool,
) -> Result<MigrationReport, String> {
    let Some(source_dir) = legacy_dir(env_map) else {
        return Err("no legacy ~/.config/opencode directory found".to_owned());
    };
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("failed to create {}: {e}", target_dir.display()))?;

    let mut copied_files = Vec::new();
    let mut skipped_files = Vec::new();
    let mut warnings = Vec::new();

    for name in COPY_FILES {
        let src = source_dir.join(name);
        if !src.is_file() {
            continue;
        }
        let dst = target_dir.join(name);
        if dst.exists() && !overwrite_config {
            skipped_files.push((*name).to_owned());
            continue;
        }
        copy_preserving_mode(&src, &dst).map_err(|e| format!("failed copying {name}: {e}"))?;
        copied_files.push((*name).to_owned());
    }

    let legacy_cfg = if source_dir.join("opencode.jsonc").is_file() {
        Some(source_dir.join("opencode.jsonc"))
    } else if source_dir.join("opencode.json").is_file() {
        Some(source_dir.join("opencode.json"))
    } else {
        None
    };

    let mut migrated_config = None;
    if let Some(src_cfg) = legacy_cfg {
        let target_cfg = target_dir.join("escape.jsonc");
        if target_cfg.exists() && !overwrite_config {
            skipped_files.push("escape.jsonc".to_owned());
            warnings.push(
                "escape.jsonc already exists; skipped overwriting (pass overwrite=true to replace)"
                    .to_owned(),
            );
        } else {
            let text = std::fs::read_to_string(&src_cfg)
                .map_err(|e| format!("failed reading {}: {e}", src_cfg.display()))?;
            let parsed = parse_jsonc(&text)
                .map_err(|e| format!("failed parsing {}: {e}", src_cfg.display()))?;
            let (normalized, diags) =
                crate::normalize::normalize(Some(&src_cfg.to_string_lossy()), parsed);
            for diag in diags {
                warnings.push(format!("{}: {}", diag.path, diag.message));
            }
            let mut obj = match normalized {
                Some(Value::Object(map)) => map,
                _ => Map::new(),
            };
            obj.insert("$schema".to_owned(), Value::String(SCHEMA_URL.to_owned()));
            // Ensure legacy `$schema` or `*.env` ask defaults do not carry over silently.
            if target_cfg.is_file()
                && let Ok(existing) = std::fs::read_to_string(&target_cfg)
            {
                let _ = history::save_backup(target_dir, 0, "pre-migrate", &existing);
            }
            let bytes = serde_json::to_vec_pretty(&Value::Object(obj))
                .map_err(|e| format!("failed encoding escape.jsonc: {e}"))?;
            let tmp = target_cfg.with_extension("jsonc.migrate.tmp");
            std::fs::write(&tmp, bytes)
                .map_err(|e| format!("failed writing {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, &target_cfg)
                .map_err(|e| format!("failed installing {}: {e}", target_cfg.display()))?;
            migrated_config = Some(target_cfg.to_string_lossy().into_owned());
        }
    }

    Ok(MigrationReport {
        source_dir: source_dir.to_string_lossy().into_owned(),
        target_dir: target_dir.to_string_lossy().into_owned(),
        copied_files,
        migrated_config,
        skipped_files,
        warnings,
    })
}

fn copy_preserving_mode(src: &Path, dst: &Path) -> std::io::Result<()> {
    let bytes = std::fs::read(src)?;
    let tmp = dst.with_extension("migrate.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        if let Ok(meta) = std::fs::metadata(src) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
    }
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

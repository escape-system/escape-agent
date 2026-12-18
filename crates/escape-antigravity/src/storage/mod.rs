//! Account pool persistence (`antigravity-accounts.json` V4 with V1–V3 migration),
//! token hashing, atomic writes, restricted permissions, and `.gitignore` updates.

mod migrate;

#[cfg(test)]
mod tests;

pub use migrate::migrate_to_v4;

use crate::config::resolve_config_dir;
use crate::error::{AntigravityError, Result};
use crate::fingerprint::{Fingerprint, FingerprintVersion};
use migrate::deduplicate_accounts;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Latest account storage schema version.
pub const CURRENT_STORAGE_VERSION: u32 = 4;

/// Cached per-model-group quota summary stored alongside an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QuotaGroupSnapshot {
    /// Fraction used `0.0..=1.0` or percentage `0.0..=100.0` (normalized helper converts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    /// Percentage used (`0..=100`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    /// Reset timestamp in epoch milliseconds, if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time_ms: Option<i64>,
    /// Human-readable display label derived from the live API models sharing this quota pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Canonical base model IDs covered by this quota pool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
}

/// Cached quota snapshot across logical groups (`claude`, `gemini-pro`, `gemini-flash`, `gemini-cli`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CachedAccountQuota {
    /// Timestamp when this quota snapshot was recorded (epoch ms).
    #[serde(default)]
    pub updated_at: i64,
    /// Per-group quota map (`claude`, `gemini-pro`, `gemini-flash`, `gemini-cli`).
    #[serde(default)]
    pub groups: BTreeMap<String, QuotaGroupSnapshot>,
}

/// Persistent metadata for a single Google Antigravity account in V4 format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountMetadataV4 {
    /// Account email (also used for cross-source deduplication).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Optional user-friendly account label (synced with `escape-store`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Google OAuth 2.0 refresh token.
    pub refresh_token: String,
    /// Explicit user project ID (`cloudaicompanionProject` override).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Managed project ID provisioned via Cloud Code Assist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_project_id: Option<String>,
    /// Timestamp when the account was added (epoch ms).
    #[serde(default)]
    pub added_at: i64,
    /// Timestamp when the account was last used (epoch ms).
    #[serde(default)]
    pub last_used: i64,
    /// User-enabled toggle (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Per-quota-key rate-limit reset timestamps (`<family>[:<model>]` -> epoch ms).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub rate_limit_reset_times: HashMap<String, i64>,
    /// Account subscription tier (e.g. `"free"`, `"pro"`, `"ultra"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tier: Option<String>,
    /// Soft quota & status cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_quota: Option<CachedAccountQuota>,
    /// Account flagged for Google verification (`403 validation_required`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verification_required: bool,
    /// Timestamp when `verification_required` was recorded (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_required_at: Option<i64>,
    /// Reason or error message accompanying verification flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_required_reason: Option<String>,
    /// Verification URL returned by Google, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_url: Option<String>,
    /// Flag indicating OAuth refresh token was permanently revoked (`invalid_grant`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revoked: bool,
    /// Current device fingerprint assigned to this account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    /// Previous device fingerprints archived prior to regeneration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fingerprint_history: Vec<FingerprintVersion>,
    /// Stable short SHA-256 hash ID derived from [`AccountMetadataV4::refresh_token`].
    #[serde(default)]
    pub token_hash: String,
    /// Linked `escape-store` credential ID if synced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_credential_id: Option<String>,
}

const fn default_true() -> bool {
    true
}

impl AccountMetadataV4 {
    /// Ensure [`Self::token_hash`] is populated from [`Self::refresh_token`].
    pub fn ensure_token_hash(&mut self) {
        if self.token_hash.is_empty() && !self.refresh_token.is_empty() {
            self.token_hash = account_token_hash(&self.refresh_token);
        }
    }
}

/// Top-level `antigravity-accounts.json` V4 persistence format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStorageV4 {
    /// Storage schema version (always [`CURRENT_STORAGE_VERSION`] on save).
    pub version: u32,
    /// Pool of configured Google accounts.
    pub accounts: Vec<AccountMetadataV4>,
    /// Fallback active account index across families.
    #[serde(default)]
    pub active_index: usize,
    /// Per-family sticky active indices (`"claude"`, `"gemini"`).
    #[serde(default)]
    pub active_index_by_family: HashMap<String, usize>,
}

impl Default for AccountStorageV4 {
    fn default() -> Self {
        Self {
            version: CURRENT_STORAGE_VERSION,
            accounts: Vec::new(),
            active_index: 0,
            active_index_by_family: HashMap::new(),
        }
    }
}

/// Compute a stable 16-hex-character SHA-256 hash of a raw refresh token.
#[must_use]
pub fn account_token_hash(refresh_token: &str) -> String {
    let digest = Sha256::digest(refresh_token.as_bytes());
    escape_types::hex::encode(&digest[..8])
}

/// Default location of `antigravity-accounts.json`.
#[must_use]
pub fn default_accounts_path(config_dir: Option<&Path>) -> PathBuf {
    config_dir
        .map_or_else(resolve_config_dir, PathBuf::from)
        .join("antigravity-accounts.json")
}

/// Load `antigravity-accounts.json` from `path`, transparently migrating V1/V2/V3 schemas to V4.
pub fn load_accounts(path: &Path) -> Result<AccountStorageV4> {
    if !path.exists() {
        return Ok(AccountStorageV4::default());
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(AccountStorageV4::default());
    }
    let value: serde_json::Value = serde_json::from_str(&raw).map_err(|err| {
        AntigravityError::Storage(format!(
            "corrupted account storage at {}: {err}",
            path.display()
        ))
    })?;
    migrate_to_v4(value)
}

/// Atomically persist `storage` to `path` with owner-only permissions (`0600` on Unix)
static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Create a fresh unique temp file with `0o600` Unix permissions before writing,
/// preventing any `0o644` -> `0o600` creation race, then atomically rename to `path`.
pub(crate) fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("private");
    let tmp_path = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// and ensure parent `.gitignore` ignores `antigravity-accounts.json`.
pub fn save_accounts(path: &Path, storage: &AccountStorageV4) -> Result<()> {
    let mut normalized = storage.clone();
    normalized.version = CURRENT_STORAGE_VERSION;
    for acct in &mut normalized.accounts {
        acct.ensure_token_hash();
    }
    deduplicate_accounts(&mut normalized);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        ensure_gitignore(parent, path.file_name().and_then(|n| n.to_str()))?;
    }

    let json = serde_json::to_string_pretty(&normalized)?;
    write_private_atomic(path, json.as_bytes())?;
    Ok(())
}

fn ensure_gitignore(dir: &Path, filename: Option<&str>) -> Result<()> {
    let Some(name) = filename else {
        return Ok(());
    };
    let gitignore_path = dir.join(".gitignore");
    let existing = if gitignore_path.is_file() {
        std::fs::read_to_string(&gitignore_path)?
    } else {
        String::new()
    };
    if existing.lines().any(|line| line.trim() == name) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(name);
    updated.push('\n');
    std::fs::write(gitignore_path, updated)?;
    Ok(())
}

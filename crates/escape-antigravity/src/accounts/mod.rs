//! Multi-account pool manager supporting sticky, round-robin, and hybrid rotation,
//! per-family rate-limit tracking, soft quota gates, verification flags, and disk sync.

mod selection;
mod state;

#[cfg(test)]
mod tests;

use crate::config::AntigravityConfig;
use crate::constants::HeaderStyle;
use crate::error::Result;
use crate::rotation::{HealthScoreTracker, TokenBucketTracker};
use crate::storage::{AccountMetadataV4, AccountStorageV4, load_accounts, save_accounts};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Coarse model family used for independent sticky cursors and base quota buckets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelFamily {
    /// Claude models served through Antigravity Cloud Code.
    Claude,
    /// Gemini models served through Antigravity Hub or Gemini CLI quota pools.
    Gemini,
}

impl ModelFamily {
    /// Canonical storage cursor key (`"claude"` or `"gemini"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }

    /// Infer [`ModelFamily`] from a resolved or raw model name.
    #[must_use]
    pub fn from_model(model: &str) -> Self {
        if model.to_ascii_lowercase().contains("claude") {
            Self::Claude
        } else {
            Self::Gemini
        }
    }
}

const QUOTA_MODEL_TIER_SUFFIXES: &[&str] = &[
    "-tiered-xhigh",
    "-tiered-high",
    "-tiered-medium",
    "-tiered-low",
    "-tiered-minimal",
    "-tiered",
    "-xhigh",
    "-minimal",
    "-medium",
    "-high",
    "-low",
    "-thinking",
];

/// Normalize a model reference or raw Cloud Code model ID to its canonical
/// quota base model ID (e.g. `google/antigravity-gemini-4-argon#high` or
/// `gemini-4-argon-low` -> `gemini-4-argon`).
#[must_use]
pub fn canonical_quota_model_id(model: &str) -> String {
    let without_variant = model.trim().split('#').next().unwrap_or_default().trim();
    let without_provider = without_variant
        .strip_prefix("google/")
        .unwrap_or(without_variant);
    let lower = without_provider.to_ascii_lowercase();
    let base = lower.strip_prefix("antigravity-").unwrap_or(&lower);
    for suffix in QUOTA_MODEL_TIER_SUFFIXES {
        if let Some(stripped) = base.strip_suffix(suffix)
            && !stripped.is_empty()
        {
            return stripped.to_owned();
        }
    }
    base.to_owned()
}

/// Build the primary quota key used to isolate rate limits by family, header style, and model.
#[must_use]
pub fn quota_key(family: ModelFamily, style: HeaderStyle, model: Option<&str>) -> String {
    let base = match family {
        ModelFamily::Claude => "claude".to_owned(),
        ModelFamily::Gemini => match style {
            HeaderStyle::Antigravity => "gemini-antigravity".to_owned(),
            HeaderStyle::GeminiCli => "gemini-cli".to_owned(),
        },
    };
    if let Some(m) = model {
        let canonical = canonical_quota_model_id(m);
        if !canonical.is_empty() {
            return format!("{base}:{canonical}");
        }
    }
    base
}

/// Determine the quota-cache group name used for soft-quota threshold checks.
#[must_use]
pub fn soft_quota_group(family: ModelFamily, style: HeaderStyle, model: &str) -> &'static str {
    if family == ModelFamily::Claude {
        return "claude";
    }
    if style == HeaderStyle::GeminiCli {
        return "gemini-cli";
    }
    let lower = model.to_ascii_lowercase();
    if lower.contains("flash") || lower.contains("hydrogen") || lower.contains("helium") {
        "gemini-flash"
    } else {
        "gemini-pro"
    }
}

/// Selection outcome produced by [`AccountManager::select_for_request`].
#[derive(Debug, Clone)]
pub struct SelectedAccount {
    /// Index in the account pool.
    pub index: usize,
    /// Snapshot of account metadata at selection time.
    pub account: AccountMetadataV4,
}

/// Account manager owning the persistent pool and live rotation state.
#[derive(Debug)]
pub struct AccountManager {
    pub(super) storage_path: Option<PathBuf>,
    pub(super) storage: AccountStorageV4,
    pub(super) health: HealthScoreTracker,
    pub(super) buckets: TokenBucketTracker,
    pub(super) cfg: AntigravityConfig,
    pub(super) cursor_offset: usize,
}

impl AccountManager {
    /// Load or initialize an [`AccountManager`] backed by `storage_path` (if provided).
    pub fn load(storage_path: Option<PathBuf>, cfg: AntigravityConfig) -> Result<Self> {
        let storage = match &storage_path {
            Some(path) => load_accounts(path)?,
            None => AccountStorageV4::default(),
        };
        Ok(Self::from_storage(storage_path, storage, cfg))
    }

    /// Construct from an in-memory [`AccountStorageV4`].
    #[must_use]
    pub fn from_storage(
        storage_path: Option<PathBuf>,
        mut storage: AccountStorageV4,
        cfg: AntigravityConfig,
    ) -> Self {
        let cursor_offset = if cfg.pid_offset_enabled && !storage.accounts.is_empty() {
            (std::process::id() as usize) % storage.accounts.len()
        } else {
            0
        };
        for acct in &mut storage.accounts {
            acct.ensure_token_hash();
        }
        let health = HealthScoreTracker::new(cfg.health_score.clone());
        let buckets = TokenBucketTracker::new(cfg.token_bucket.clone());
        Self {
            storage_path,
            storage,
            health,
            buckets,
            cfg,
            cursor_offset,
        }
    }

    /// Replace configuration at runtime without discarding persisted accounts.
    pub fn update_config(&mut self, cfg: AntigravityConfig) {
        self.cfg = cfg;
    }

    /// Storage file path, if file-backed.
    #[must_use]
    pub fn storage_path(&self) -> Option<&Path> {
        self.storage_path.as_deref()
    }

    /// Number of configured accounts in the pool.
    #[must_use]
    pub fn len(&self) -> usize {
        self.storage.accounts.len()
    }

    /// Return `true` when zero accounts are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.storage.accounts.is_empty()
    }

    /// Immutable view of all stored accounts.
    #[must_use]
    pub fn accounts(&self) -> &[AccountMetadataV4] {
        &self.storage.accounts
    }

    /// Immutable snapshot of V4 storage.
    #[must_use]
    pub fn storage_snapshot(&self) -> &AccountStorageV4 {
        &self.storage
    }

    /// Persist changes to disk if configured with a `storage_path`.
    pub fn save(&self) -> Result<()> {
        if let Some(ref path) = self.storage_path {
            save_accounts(path, &self.storage)?;
        }
        Ok(())
    }
}

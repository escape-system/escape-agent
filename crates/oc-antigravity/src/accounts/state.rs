//! Account pool mutations, verification/revocation transitions, and state inspection.

use super::{AccountManager, ModelFamily, quota_key};
use crate::constants::HeaderStyle;
use crate::error::{AntigravityError, Result};
use crate::fingerprint::{FingerprintVersion, MAX_FINGERPRINT_HISTORY, generate_fingerprint};
use crate::rotation::{RateLimitReason, calculate_backoff_ms};
use crate::storage::{AccountMetadataV4, CachedAccountQuota, account_token_hash};
use std::collections::HashMap;

impl AccountManager {
    /// Add or update an account by email (or refresh token) and persist.
    pub fn upsert_account(
        &mut self,
        mut account: AccountMetadataV4,
        make_active: bool,
    ) -> Result<usize> {
        account.ensure_token_hash();
        let existing_idx = self.storage.accounts.iter().position(|existing| {
            if let (Some(a), Some(b)) = (&existing.email, &account.email)
                && a.eq_ignore_ascii_case(b)
            {
                return true;
            }
            existing.refresh_token == account.refresh_token
                || existing.token_hash == account.token_hash
        });

        let idx = if let Some(pos) = existing_idx {
            let prev = &self.storage.accounts[pos];
            if account.added_at == 0 {
                account.added_at = prev.added_at;
            }
            if account.fingerprint.is_none() {
                account.fingerprint.clone_from(&prev.fingerprint);
            }
            if account.fingerprint_history.is_empty() {
                account
                    .fingerprint_history
                    .clone_from(&prev.fingerprint_history);
            }
            if account.store_credential_id.is_none() {
                account
                    .store_credential_id
                    .clone_from(&prev.store_credential_id);
            }
            self.storage.accounts[pos] = account;
            pos
        } else {
            self.storage.accounts.push(account);
            self.storage.accounts.len() - 1
        };

        if make_active {
            self.storage.active_index = idx;
            self.storage
                .active_index_by_family
                .insert("claude".to_owned(), idx);
            self.storage
                .active_index_by_family
                .insert("gemini".to_owned(), idx);
        }

        self.save()?;
        Ok(idx)
    }

    /// Find an account index by `0`-based index, email, label, `token_hash`, or `store_credential_id`.
    #[must_use]
    pub fn find_account(&self, identifier: &str) -> Option<usize> {
        let needle = identifier.trim();
        if needle.is_empty() {
            return None;
        }
        if let Ok(idx) = needle.parse::<usize>()
            && idx < self.storage.accounts.len()
        {
            return Some(idx);
        }
        self.storage.accounts.iter().position(|a| {
            a.token_hash.eq_ignore_ascii_case(needle)
                || a.email
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(needle))
                || a.label
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case(needle))
                || a.store_credential_id
                    .as_deref()
                    .is_some_and(|id| id == needle)
        })
    }

    /// Look up the current pool index matching `account_hash`.
    #[must_use]
    pub fn find_index_by_hash(&self, account_hash: &str) -> Option<usize> {
        self.storage
            .accounts
            .iter()
            .position(|a| a.token_hash == account_hash)
    }

    /// Set the sticky active account across both families.
    pub fn select_account(&mut self, index: usize) -> Result<()> {
        if index >= self.storage.accounts.len() {
            return Err(AntigravityError::NoAccounts(format!(
                "account index {index} out of bounds"
            )));
        }
        self.storage.active_index = index;
        self.storage
            .active_index_by_family
            .insert("claude".to_owned(), index);
        self.storage
            .active_index_by_family
            .insert("gemini".to_owned(), index);
        self.save()
    }

    /// Enable or disable an account.
    pub fn set_enabled(&mut self, index: usize, enabled: bool) -> Result<()> {
        let acct = self.storage.accounts.get_mut(index).ok_or_else(|| {
            AntigravityError::NoAccounts(format!("account index {index} out of bounds"))
        })?;
        acct.enabled = enabled;
        self.save()
    }

    /// Remove an account from the pool, adjusting cursors safely, and returning the removed entry.
    pub fn remove_account(&mut self, index: usize) -> Result<AccountMetadataV4> {
        if index >= self.storage.accounts.len() {
            return Err(AntigravityError::NoAccounts(format!(
                "account index {index} out of bounds"
            )));
        }
        let removed = self.storage.accounts.remove(index);
        if self.storage.accounts.is_empty() {
            self.storage.active_index = 0;
            self.storage.active_index_by_family.clear();
        } else {
            let max_idx = self.storage.accounts.len() - 1;
            self.storage.active_index = self.storage.active_index.min(max_idx);
            for cursor in self.storage.active_index_by_family.values_mut() {
                *cursor = (*cursor).min(max_idx);
            }
        }
        self.save()?;
        Ok(removed)
    }

    /// Record a successful upstream call on `index`.
    pub fn mark_success(&mut self, index: usize, now_ms: i64) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            acct.last_used = now_ms;
            acct.verification_required = false;
            acct.verification_required_at = None;
            acct.verification_required_reason = None;
            acct.verification_url = None;
            self.health.record_success(&acct.token_hash, now_ms);
        }
        self.save()
    }

    /// Refund 1 token bucket credit if a local/transport error aborted before calling upstream.
    pub fn refund_token(&mut self, index: usize, now_ms: i64) {
        if let Some(acct) = self.storage.accounts.get(index) {
            self.buckets.refund(&acct.token_hash, now_ms);
        }
    }

    /// Record a rate limit / transient capacity hit and compute cooldown reset timestamp.
    #[allow(clippy::too_many_arguments)]
    pub fn mark_rate_limited(
        &mut self,
        index: usize,
        family: ModelFamily,
        style: HeaderStyle,
        model: Option<&str>,
        reason: RateLimitReason,
        retry_after_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<i64> {
        let default_ms = i64::try_from(self.cfg.default_retry_after_seconds.saturating_mul(1000))
            .unwrap_or(60_000);
        let max_ms =
            i64::try_from(self.cfg.max_backoff_seconds.saturating_mul(1000)).unwrap_or(60_000);

        let key = quota_key(family, style, model);
        let Some(acct) = self.storage.accounts.get_mut(index) else {
            return Ok(default_ms);
        };
        let failures = self.health.record_rate_limit(&acct.token_hash, now_ms);
        let delay = calculate_backoff_ms(reason, failures, retry_after_ms, default_ms, max_ms);
        let reset_at = now_ms + delay;
        acct.rate_limit_reset_times.insert(key, reset_at);
        self.save()?;
        Ok(delay)
    }

    /// Record a non-429 failure on `index` (returns current consecutive failures).
    pub fn mark_failure(&mut self, index: usize, now_ms: i64) -> u32 {
        if let Some(acct) = self.storage.accounts.get(index) {
            self.health.record_failure(&acct.token_hash, now_ms)
        } else {
            1
        }
    }

    /// Flag an account as requiring Google identity verification (`403 validation_required`).
    pub fn mark_verification_required(
        &mut self,
        index: usize,
        reason: Option<String>,
        url: Option<String>,
        now_ms: i64,
    ) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            acct.verification_required = true;
            acct.verification_required_at = Some(now_ms);
            acct.verification_required_reason = reason;
            acct.verification_url = url;
        }
        self.save()
    }

    /// Clear `verification_required` flags (e.g. after re-enabling or re-login).
    pub fn clear_verification_required(&mut self, index: usize) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            acct.verification_required = false;
            acct.verification_required_at = None;
            acct.verification_required_reason = None;
            acct.verification_url = None;
        }
        self.save()
    }

    /// Mark an account's refresh token permanently revoked (`invalid_grant`).
    pub fn mark_revoked(&mut self, index: usize) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            acct.revoked = true;
        }
        self.save()
    }

    /// Update an account's refresh token after Google token rotation.
    pub fn apply_token_rotation(
        &mut self,
        index: usize,
        new_refresh_token: String,
    ) -> Result<Option<String>> {
        let Some(acct) = self.storage.accounts.get_mut(index) else {
            return Ok(None);
        };
        if acct.refresh_token == new_refresh_token {
            return Ok(None);
        }
        let store_id = acct.store_credential_id.clone();
        let old_hash = acct.token_hash.clone();
        acct.refresh_token = new_refresh_token;
        acct.token_hash = account_token_hash(&acct.refresh_token);
        let new_hash = acct.token_hash.clone();
        acct.revoked = false;
        self.health.rename_key(&old_hash, &new_hash);
        self.buckets.rename_key(&old_hash, &new_hash);
        self.save()?;
        Ok(store_id)
    }

    /// Update an account's `store_credential_id`.
    pub fn set_store_credential_id(&mut self, index: usize, cred_id: String) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            acct.store_credential_id = Some(cred_id);
        }
        self.save()
    }

    /// Cache the managed project ID and subscription tier discovered via `loadCodeAssist`.
    ///
    /// Only fields that changed are rewritten, and nothing is persisted when both values
    /// already match the stored account.
    pub fn cache_project_context(
        &mut self,
        index: usize,
        managed_project_id: Option<String>,
        tier_id: Option<String>,
    ) -> Result<()> {
        let Some(acct) = self.storage.accounts.get_mut(index) else {
            return Ok(());
        };
        let mut changed = false;
        if let Some(managed) = managed_project_id
            && acct.managed_project_id.as_deref() != Some(managed.as_str())
        {
            acct.managed_project_id = Some(managed);
            changed = true;
        }
        if let Some(tier) = tier_id
            && acct.cached_tier.as_deref() != Some(tier.as_str())
        {
            acct.cached_tier = Some(tier);
            changed = true;
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    /// Update cached quota snapshot and optional tier label on an account.
    pub fn update_quota_snapshot(
        &mut self,
        index: usize,
        quota: CachedAccountQuota,
        tier: Option<String>,
    ) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            acct.cached_quota = Some(quota);
            if tier.is_some() {
                acct.cached_tier = tier;
            }
        }
        self.save()
    }

    /// Archive existing fingerprint and generate a new one for `index`.
    pub fn regenerate_fingerprint(
        &mut self,
        index: usize,
        reason: &str,
        now_ms: i64,
        hub_version: &str,
    ) -> Result<()> {
        if let Some(acct) = self.storage.accounts.get_mut(index) {
            if let Some(prev) = acct.fingerprint.take() {
                acct.fingerprint_history.insert(
                    0,
                    FingerprintVersion {
                        fingerprint: prev,
                        timestamp: now_ms,
                        reason: reason.to_owned(),
                    },
                );
                acct.fingerprint_history.truncate(MAX_FINGERPRINT_HISTORY);
            }
            acct.fingerprint = Some(generate_fingerprint(now_ms, hub_version));
        }
        self.save()
    }

    /// Remove rate limit entries whose `reset_at <= now_ms`.
    pub fn clear_expired_rate_limits(&mut self, now_ms: i64) {
        for acct in &mut self.storage.accounts {
            acct.rate_limit_reset_times
                .retain(|_, reset_at| *reset_at > now_ms);
        }
    }

    /// Current health score snapshot by index (useful for CLI/HTTP status endpoints).
    pub fn health_score_for(&mut self, index: usize, now_ms: i64) -> Option<f64> {
        let acct = self.storage.accounts.get(index)?;
        Some(self.health.score(&acct.token_hash, now_ms))
    }

    /// Return rate-limit keys still active at `now_ms` for account `index`.
    #[must_use]
    pub fn active_rate_limits(&self, index: usize, now_ms: i64) -> HashMap<String, i64> {
        let Some(acct) = self.storage.accounts.get(index) else {
            return HashMap::new();
        };
        acct.rate_limit_reset_times
            .iter()
            .filter(|&(_, &reset)| reset > now_ms)
            .map(|(k, v)| (k.clone(), *v))
            .collect()
    }
}

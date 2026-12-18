//! Request-time account rotation bookkeeping: selection, waits, success/rate-limit/failure marks.

use super::AntigravityService;
use super::sync::lock_accounts;
use crate::accounts::{ModelFamily, SelectedAccount};
use crate::constants::HeaderStyle;
use crate::error::Result;
use crate::rotation::RateLimitReason;
use rand::RngCore;
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

impl AntigravityService {
    pub(crate) fn select_account_for_request_excluding_hashes(
        &self,
        family: ModelFamily,
        style: HeaderStyle,
        model: &str,
        excluded_hashes: &HashSet<String>,
        preferred_credential_id: Option<&str>,
    ) -> Result<Option<SelectedAccount>> {
        let mut mgr = lock_accounts(&self.inner.accounts)?;
        let excluded: Vec<usize> = mgr
            .accounts()
            .iter()
            .enumerate()
            .filter_map(|(i, acct)| excluded_hashes.contains(&acct.token_hash).then_some(i))
            .collect();
        Ok(mgr.select_for_request_preferred(
            family,
            style,
            model,
            now_ms(),
            &excluded,
            preferred_credential_id,
        ))
    }

    pub(crate) fn min_wait_ms(
        &self,
        family: ModelFamily,
        style: HeaderStyle,
        model: Option<&str>,
    ) -> Result<Option<i64>> {
        let mgr = lock_accounts(&self.inner.accounts)?;
        Ok(mgr.min_wait_time_ms(family, style, model, now_ms()))
    }

    pub(crate) fn mark_success_by_hash(&self, account_hash: &str) {
        if let Ok(mut mgr) = lock_accounts(&self.inner.accounts)
            && let Some(idx) = mgr.find_index_by_hash(account_hash)
        {
            let _ = mgr.mark_success(idx, now_ms());
        }
    }

    pub(crate) fn refund_token_by_hash(&self, account_hash: &str) {
        if let Ok(mut mgr) = lock_accounts(&self.inner.accounts)
            && let Some(idx) = mgr.find_index_by_hash(account_hash)
        {
            mgr.refund_token(idx, now_ms());
        }
    }

    pub(crate) fn mark_rate_limited_by_hash(
        &self,
        account_hash: &str,
        family: ModelFamily,
        style: HeaderStyle,
        model: Option<&str>,
        reason: RateLimitReason,
        retry_after_ms: Option<i64>,
    ) -> i64 {
        if let Ok(mut mgr) = lock_accounts(&self.inner.accounts)
            && let Some(idx) = mgr.find_index_by_hash(account_hash)
        {
            mgr.mark_rate_limited(idx, family, style, model, reason, retry_after_ms, now_ms())
                .unwrap_or(60_000)
        } else {
            60_000
        }
    }

    pub(crate) fn mark_verification_required_by_hash(
        &self,
        account_hash: &str,
        reason: Option<String>,
        url: Option<String>,
    ) {
        if let Ok(mut mgr) = lock_accounts(&self.inner.accounts)
            && let Some(idx) = mgr.find_index_by_hash(account_hash)
        {
            let _ = mgr.mark_verification_required(idx, reason, url, now_ms());
        }
    }

    pub(crate) fn mark_failure_by_hash(&self, account_hash: &str) -> u32 {
        lock_accounts(&self.inner.accounts).map_or(1, |mut mgr| {
            mgr.find_index_by_hash(account_hash)
                .map_or(1, |idx| mgr.mark_failure(idx, now_ms()))
        })
    }
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(super) fn short_random_hex() -> String {
    let mut b = [0u8; 12];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}

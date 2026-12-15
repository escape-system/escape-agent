//! Rate-limit, soft-quota, and strategy-driven account selection for [`AccountManager`].

use super::{
    AccountManager, ModelFamily, SelectedAccount, canonical_quota_model_id, quota_key,
    soft_quota_group,
};
use crate::config::{AccountSelectionStrategy, SchedulingMode};
use crate::constants::HeaderStyle;
use crate::rotation::{HybridCandidate, select_hybrid_account};

impl AccountManager {
    /// Check whether an account at `index` is currently rate-limited for `family` / `style` / `model`.
    #[must_use]
    pub fn is_rate_limited(
        &self,
        index: usize,
        family: ModelFamily,
        style: HeaderStyle,
        model: Option<&str>,
        now_ms: i64,
    ) -> bool {
        let Some(acct) = self.storage.accounts.get(index) else {
            return true;
        };
        let specific = quota_key(family, style, model);
        let base = quota_key(family, style, None);
        [specific, base].iter().any(|k| {
            acct.rate_limit_reset_times
                .get(k)
                .is_some_and(|&reset_at| reset_at > now_ms)
        })
    }

    /// Check whether an account exceeds configured soft quota threshold using its cached quota.
    #[must_use]
    pub fn is_soft_quota_exceeded(
        &self,
        index: usize,
        family: ModelFamily,
        style: HeaderStyle,
        model: &str,
        now_ms: i64,
    ) -> bool {
        if self.cfg.soft_quota_threshold_percent >= 100 {
            return false;
        }
        let Some(acct) = self.storage.accounts.get(index) else {
            return false;
        };
        let Some(ref cached) = acct.cached_quota else {
            return false;
        };
        let ttl_ms = i64::try_from(self.cfg.soft_quota_cache_ttl_minutes.saturating_mul(60_000))
            .unwrap_or(600_000);
        if now_ms - cached.updated_at > ttl_ms {
            tracing::debug!(
                account_index = index,
                family = family.as_str(),
                style = style.as_str(),
                group = soft_quota_group(family, style, model),
                age_ms = now_ms - cached.updated_at,
                ttl_ms,
                "antigravity: stale quota snapshot; soft quota gate fails open"
            );
            return false;
        }
        let canonical = canonical_quota_model_id(model);
        let snapshot = if style == HeaderStyle::GeminiCli {
            cached
                .groups
                .get(&format!("gemini-cli:{canonical}"))
                .or_else(|| cached.groups.get("gemini-cli"))
        } else {
            cached
                .groups
                .get(&format!("pool:{canonical}"))
                .or_else(|| cached.groups.get(&canonical))
                .or_else(|| {
                    cached
                        .groups
                        .values()
                        .find(|g| g.models.iter().any(|m| m == &canonical))
                })
                .or_else(|| cached.groups.get(soft_quota_group(family, style, model)))
        };
        let Some(snapshot) = snapshot else {
            return false;
        };
        let used = snapshot.used_percent.or_else(|| {
            snapshot
                .remaining_fraction
                .map(|rem| ((1.0 - rem.clamp(0.0, 1.0)) * 100.0).clamp(0.0, 100.0))
        });
        used.is_some_and(|u| u >= f64::from(self.cfg.soft_quota_threshold_percent))
    }

    /// Return the active sticky cursor for `family`.
    #[must_use]
    pub fn active_cursor(&self, family: ModelFamily) -> usize {
        if self.storage.accounts.is_empty() {
            return 0;
        }
        let base = self
            .storage
            .active_index_by_family
            .get(family.as_str())
            .copied()
            .unwrap_or(self.storage.active_index);
        (base + self.cursor_offset) % self.storage.accounts.len()
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_eligible_indices(
        &self,
        family: ModelFamily,
        style: HeaderStyle,
        model: &str,
        now_ms: i64,
        excluded_indices: &[usize],
        allow_verification_required: bool,
        enforce_soft_quota: bool,
    ) -> Vec<usize> {
        (0..self.storage.accounts.len())
            .filter(|&i| {
                let acct = &self.storage.accounts[i];
                acct.enabled
                    && !acct.revoked
                    && (allow_verification_required || !acct.verification_required)
                    && !excluded_indices.contains(&i)
                    && !self.is_rate_limited(i, family, style, Some(model), now_ms)
                    && (!enforce_soft_quota
                        || !self.is_soft_quota_exceeded(i, family, style, model, now_ms))
            })
            .collect()
    }

    /// Select an eligible account for the given `family` / `style` / `model`.
    /// Returns `None` if all enabled non-revoked accounts are currently rate-limited or blocked.
    #[allow(clippy::too_many_lines)]
    pub fn select_for_request(
        &mut self,
        family: ModelFamily,
        style: HeaderStyle,
        model: &str,
        now_ms: i64,
        excluded_indices: &[usize],
    ) -> Option<SelectedAccount> {
        self.select_for_request_preferred(family, style, model, now_ms, excluded_indices, None)
    }

    /// Select an eligible account, preferring the one linked to `preferred_credential_id`
    /// when it is eligible and not in `excluded_indices`.
    #[allow(clippy::too_many_lines)]
    pub fn select_for_request_preferred(
        &mut self,
        family: ModelFamily,
        style: HeaderStyle,
        model: &str,
        now_ms: i64,
        excluded_indices: &[usize],
        preferred_credential_id: Option<&str>,
    ) -> Option<SelectedAccount> {
        self.clear_expired_rate_limits(now_ms);
        if self.storage.accounts.is_empty() {
            return None;
        }

        let sticky = self.active_cursor(family);
        let all_require_verification = !self
            .storage
            .accounts
            .iter()
            .any(|a| a.enabled && !a.revoked && !a.verification_required);

        let mut eligible = self.collect_eligible_indices(
            family,
            style,
            model,
            now_ms,
            excluded_indices,
            false,
            true,
        );

        // If every enabled, non-revoked account is flagged `verification_required`, still
        // allow one probe attempt per request: if the user has since completed the browser
        // verification link, `mark_success` clears the flag automatically; otherwise upstream
        // returns a fresh verification URL instead of a misleading "no usable accounts" error.
        if eligible.is_empty() && all_require_verification {
            eligible = self.collect_eligible_indices(
                family,
                style,
                model,
                now_ms,
                excluded_indices,
                true,
                true,
            );
        }

        // Soft-quota threshold is a routing preference to spare near-limit accounts when healthier
        // accounts exist. Never lock out the pool while non-rate-limited accounts still have usable
        // headroom below upstream 429.
        if eligible.is_empty() {
            let soft_fallback = self.collect_eligible_indices(
                family,
                style,
                model,
                now_ms,
                excluded_indices,
                all_require_verification,
                false,
            );
            if !soft_fallback.is_empty() {
                tracing::debug!(
                    family = family.as_str(),
                    style = style.as_str(),
                    fallback_count = soft_fallback.len(),
                    "antigravity: all non-rate-limited accounts exceed soft quota threshold; failing open"
                );
                eligible = soft_fallback;
            }
        }

        if eligible.is_empty() {
            tracing::debug!(
                family = family.as_str(),
                style = style.as_str(),
                strategy = ?self.cfg.account_selection_strategy,
                eligible_count = 0,
                account_count = self.storage.accounts.len(),
                excluded_count = excluded_indices.len(),
                "antigravity: account selection found no eligible account"
            );
            return None;
        }

        let preferred_pick = preferred_credential_id.and_then(|pref| {
            eligible.iter().copied().find(|&idx| {
                self.storage.accounts[idx].store_credential_id.as_deref() == Some(pref)
            })
        });
        let picked = if let Some(pref_idx) = preferred_pick {
            pref_idx
        } else {
            match self.cfg.account_selection_strategy {
                AccountSelectionStrategy::Sticky => {
                    if eligible.contains(&sticky) {
                        sticky
                    } else {
                        eligible[0]
                    }
                }
                AccountSelectionStrategy::RoundRobin => {
                    let start = (sticky + 1) % self.storage.accounts.len();
                    let mut found = eligible[0];
                    for offset in 0..self.storage.accounts.len() {
                        let cand = (start + offset) % self.storage.accounts.len();
                        if eligible.contains(&cand) {
                            found = cand;
                            break;
                        }
                    }
                    found
                }
                AccountSelectionStrategy::Hybrid => {
                    // Keep sticky account in `cache-first` unless unhealthy or starved.
                    if self.cfg.scheduling_mode == SchedulingMode::CacheFirst
                        && eligible.contains(&sticky)
                        && self
                            .health
                            .is_usable(&self.storage.accounts[sticky].token_hash, now_ms)
                        && self
                            .buckets
                            .available(&self.storage.accounts[sticky].token_hash, now_ms)
                            >= 1.0
                    {
                        sticky
                    } else {
                        let candidates: Vec<HybridCandidate<'_>> = eligible
                            .iter()
                            .map(|&idx| {
                                let acct = &self.storage.accounts[idx];
                                HybridCandidate {
                                    index: idx,
                                    key: acct.token_hash.as_str(),
                                    last_used_ms: acct.last_used,
                                    is_sticky: idx == sticky,
                                }
                            })
                            .collect();
                        select_hybrid_account(
                            &candidates,
                            &mut self.health,
                            &mut self.buckets,
                            self.cfg.health_score.max_score,
                            self.cfg.token_bucket.max_tokens,
                            now_ms,
                        )
                        .unwrap_or(eligible[0])
                    }
                }
            }
        };

        tracing::debug!(
            account_index = picked,
            family = family.as_str(),
            style = style.as_str(),
            strategy = ?self.cfg.account_selection_strategy,
            eligible_count = eligible.len(),
            excluded_count = excluded_indices.len(),
            "antigravity: account selected for request"
        );
        self.storage
            .active_index_by_family
            .insert(family.as_str().to_owned(), picked);
        self.storage.active_index = picked;
        if let Some(acct) = self.storage.accounts.get_mut(picked) {
            acct.last_used = now_ms;
            let _ = self.buckets.try_consume(&acct.token_hash, now_ms);
            return Some(SelectedAccount {
                index: picked,
                account: acct.clone(),
            });
        }
        None
    }

    /// Shortest wait (ms) until ANY enabled non-revoked non-verification-blocked account becomes free.
    #[must_use]
    pub fn min_wait_time_ms(
        &self,
        family: ModelFamily,
        style: HeaderStyle,
        model: Option<&str>,
        now_ms: i64,
    ) -> Option<i64> {
        let specific = quota_key(family, style, model);
        let base = quota_key(family, style, None);
        let mut min_wait: Option<i64> = None;

        for acct in &self.storage.accounts {
            if !acct.enabled || acct.revoked || acct.verification_required {
                continue;
            }
            let wait_for_acct = [specific.as_str(), base.as_str()]
                .iter()
                .filter_map(|k| acct.rate_limit_reset_times.get(*k))
                .map(|&reset| (reset - now_ms).max(0))
                .max()
                .unwrap_or(0);
            min_wait = Some(min_wait.map_or(wait_for_acct, |prev| prev.min(wait_for_acct)));
        }

        min_wait
    }

    /// Count enabled, non-revoked, non-verification-blocked accounts.
    #[must_use]
    pub fn usable_account_count(&self) -> usize {
        self.storage
            .accounts
            .iter()
            .filter(|a| a.enabled && !a.revoked && !a.verification_required)
            .count()
    }
}

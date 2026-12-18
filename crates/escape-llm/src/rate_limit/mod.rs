//! Proactive GCRA rate limiting and sliding spend-velocity guard.
//!
//! Protects API-based providers (especially Google AI Studio Tier 1's 10-minute
//! rolling spend window and per-key RPM/TPM bounds) from burst storms before an
//! HTTP request is even placed on the wire (`docs/30-tos-safe-harness.md`).

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU32;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;

/// Micro-cents per USD (`1 uc = $0.00001`).
pub const MICRO_CENTS_PER_USD: f64 = 100_000.0;

/// Rolling spend window duration (10 minutes for Google AI Studio Tier 1).
const SPEND_WINDOW: Duration = Duration::from_secs(600);

/// Per-provider proactive rate limits and optional spend-velocity ceiling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateLimitPolicy {
    /// Requests per minute ceiling (0 disables RPM gating).
    pub rpm: u32,
    /// Estimated tokens per minute ceiling (0 disables TPM gating).
    pub tpm: u32,
    /// Maximum USD spend inside any rolling 10-minute window (`None` disables).
    pub spend_cap_10m_usd: Option<f64>,
    /// Maximum concurrent in-flight requests per provider key (`None` disables).
    pub max_concurrent: Option<usize>,
}

impl RateLimitPolicy {
    /// Construct a policy for explicit RPM/TPM/spend thresholds.
    #[must_use]
    pub fn new(rpm: u32, tpm: u32, spend_cap_10m_usd: Option<f64>) -> Self {
        Self {
            rpm,
            tpm,
            spend_cap_10m_usd,
            max_concurrent: None,
        }
    }
}

/// Minimal keyed GCRA limiter matching `Quota::per_minute(rate)` burst semantics
/// (full-minute burst capacity, emission interval `60s / rate`).
#[derive(Debug)]
struct KeyedLimiter {
    emission_interval: Duration,
    burst_tolerance: Duration,
    max_cells: u32,
    tat: RwLock<BTreeMap<String, Instant>>,
}

impl KeyedLimiter {
    fn per_minute(rate: NonZeroU32) -> Self {
        let minute = Duration::from_secs(60);
        let emission_interval = minute / rate.get();
        let burst_tolerance = minute;
        Self {
            emission_interval,
            burst_tolerance,
            max_cells: rate.get(),
            tat: RwLock::new(BTreeMap::new()),
        }
    }

    fn check_key_n(&self, key: &str, cells: NonZeroU32) -> Result<(), Duration> {
        if cells.get() > self.max_cells {
            return Err(Duration::from_millis(250));
        }
        let now = Instant::now();
        let increment = self.emission_interval.saturating_mul(cells.get());
        let mut guard = self
            .tat
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tat = guard.get(key).copied().unwrap_or(now);
        let base = tat.max(now);
        let new_tat = base + increment;
        let allow_at = new_tat.checked_sub(self.burst_tolerance).unwrap_or(now);
        if allow_at > now {
            return Err(allow_at.saturating_duration_since(now));
        }
        guard.insert(key.to_owned(), new_tat);
        Ok(())
    }
}

/// Result of attempting to pass the proactive GCRA / spend guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateLimitDecision {
    Allowed,
    Delay {
        wait: Duration,
        reason: &'static str,
    },
}

#[derive(Debug)]
struct InflightSpendGuard {
    spend_inflight: Arc<RwLock<BTreeMap<String, u64>>>,
    bucket_key: String,
    cost_uc: u64,
}

impl Drop for InflightSpendGuard {
    fn drop(&mut self) {
        if self.cost_uc > 0
            && let Ok(mut inflight) = self.spend_inflight.write()
            && let Some(entry) = inflight.get_mut(&self.bucket_key)
        {
            *entry = entry.saturating_sub(self.cost_uc);
            if *entry == 0 {
                inflight.remove(&self.bucket_key);
            }
        }
    }
}

/// Owned concurrency guard; callers drop this before sleeping on 429 retries so
/// parked tasks never starve live traffic.
#[derive(Debug)]
pub struct RateLimitPermit {
    _semaphore: Option<tokio::sync::OwnedSemaphorePermit>,
    _inflight_spend: Option<InflightSpendGuard>,
}

/// Process-wide proactive rate limiter keyed by `(provider, credential_slot)`.
#[derive(Debug)]
pub struct ProviderRateLimiter {
    policies: RwLock<BTreeMap<String, RateLimitPolicy>>,
    rpm_limiters: RwLock<BTreeMap<String, Arc<KeyedLimiter>>>,
    tpm_limiters: RwLock<BTreeMap<String, Arc<KeyedLimiter>>>,
    spend_windows: RwLock<BTreeMap<String, VecDeque<(Instant, u64)>>>,
    spend_inflight: Arc<RwLock<BTreeMap<String, u64>>>,
    semaphores: RwLock<BTreeMap<String, Arc<Semaphore>>>,
}

impl Default for ProviderRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRateLimiter {
    /// Empty limiter (no limits active until configured via [`Self::set_policy`]).
    #[must_use]
    pub fn new() -> Self {
        Self {
            policies: RwLock::new(BTreeMap::new()),
            rpm_limiters: RwLock::new(BTreeMap::new()),
            tpm_limiters: RwLock::new(BTreeMap::new()),
            spend_windows: RwLock::new(BTreeMap::new()),
            spend_inflight: Arc::new(RwLock::new(BTreeMap::new())),
            semaphores: RwLock::new(BTreeMap::new()),
        }
    }

    /// Install or replace the proactive policy for `provider` (case-insensitive).
    pub fn set_policy(&self, provider: &str, policy: RateLimitPolicy) {
        let id = provider.trim().to_ascii_lowercase();
        if let Ok(mut guard) = self.policies.write() {
            guard.insert(id.clone(), policy);
        }
        if let Some(rpm) = NonZeroU32::new(policy.rpm)
            && let Ok(mut guard) = self.rpm_limiters.write()
        {
            guard.insert(id.clone(), Arc::new(KeyedLimiter::per_minute(rpm)));
        } else if let Ok(mut guard) = self.rpm_limiters.write() {
            guard.remove(&id);
        }
        if let Some(tpm) = NonZeroU32::new(policy.tpm)
            && let Ok(mut guard) = self.tpm_limiters.write()
        {
            // Keep burst capacity capped to the full minute quota so an entire
            // prompt's token estimate can pass if within the minute budget.
            guard.insert(id.clone(), Arc::new(KeyedLimiter::per_minute(tpm)));
        } else if let Ok(mut guard) = self.tpm_limiters.write() {
            guard.remove(&id);
        }
        if let Some(conc) = policy.max_concurrent.filter(|&c| c > 0)
            && let Ok(mut guard) = self.semaphores.write()
        {
            guard.insert(id, Arc::new(Semaphore::new(conc)));
        } else if let Ok(mut guard) = self.semaphores.write() {
            guard.remove(&id);
        }
    }

    /// Install a default policy only if `provider` has no policy set yet.
    pub fn set_policy_if_unset(&self, provider: &str, policy: RateLimitPolicy) {
        let id = provider.trim().to_ascii_lowercase();
        let exists = self.policies.read().is_ok_and(|g| g.contains_key(&id));
        if !exists {
            self.set_policy(provider, policy);
        }
    }

    /// Clear every configured policy (useful in tests).
    pub fn clear(&self) {
        if let Ok(mut g) = self.policies.write() {
            g.clear();
        }
        if let Ok(mut g) = self.rpm_limiters.write() {
            g.clear();
        }
        if let Ok(mut g) = self.tpm_limiters.write() {
            g.clear();
        }
        if let Ok(mut g) = self.spend_windows.write() {
            g.clear();
        }
        if let Ok(mut g) = self.spend_inflight.write() {
            g.clear();
        }
        if let Ok(mut g) = self.semaphores.write() {
            g.clear();
        }
    }

    /// Check RPM, TPM, and rolling 10-minute USD spend ceiling once without sleeping or mutating settled spend.
    pub fn check_once(
        &self,
        provider: &str,
        bucket_key: &str,
        estimated_tokens: u32,
        estimated_cost_usd: f64,
    ) -> RateLimitDecision {
        self.check_and_maybe_reserve(
            provider,
            bucket_key,
            estimated_tokens,
            estimated_cost_usd,
            false,
        )
        .0
    }

    fn check_and_maybe_reserve(
        &self,
        provider: &str,
        bucket_key: &str,
        estimated_tokens: u32,
        estimated_cost_usd: f64,
        reserve_inflight: bool,
    ) -> (RateLimitDecision, Option<InflightSpendGuard>) {
        let id = provider.trim().to_ascii_lowercase();
        let policy = self.policies.read().ok().and_then(|g| g.get(&id).copied());
        let Some(policy) = policy else {
            return (RateLimitDecision::Allowed, None);
        };

        if let Some(rpm) = self
            .rpm_limiters
            .read()
            .ok()
            .and_then(|g| g.get(&id).cloned())
            && let Err(wait) = rpm.check_key_n(bucket_key, NonZeroU32::MIN)
        {
            return (
                RateLimitDecision::Delay {
                    wait,
                    reason: "proactive GCRA RPM limit",
                },
                None,
            );
        }

        if let Some(tpm) = self
            .tpm_limiters
            .read()
            .ok()
            .and_then(|g| g.get(&id).cloned())
        {
            let clamped = estimated_tokens.clamp(1, policy.tpm.max(1));
            if let Some(cells) = NonZeroU32::new(clamped)
                && let Err(wait) = tpm.check_key_n(bucket_key, cells)
            {
                return (
                    RateLimitDecision::Delay {
                        wait,
                        reason: "proactive GCRA TPM limit",
                    },
                    None,
                );
            }
        }

        let mut reservation = None;
        if let Some(cap_usd) = policy
            .spend_cap_10m_usd
            .filter(|&v| v.is_finite() && v > 0.0)
        {
            let cap_uc = usd_to_uc(cap_usd);
            let cost_uc = usd_to_uc(estimated_cost_usd.max(0.0));
            let now = Instant::now();
            if let Ok(mut windows) = self.spend_windows.write()
                && let Ok(mut inflight_map) = self.spend_inflight.write()
            {
                let window = windows.entry(bucket_key.to_owned()).or_default();
                prune_window(window, now);
                let settled: u64 = window.iter().map(|(_, uc)| *uc).sum();
                let inflight: u64 = inflight_map.get(bucket_key).copied().unwrap_or(0);
                let used = settled.saturating_add(inflight);
                if used.saturating_add(cost_uc) > cap_uc {
                    if let Some((oldest, _)) = window.front() {
                        let elapsed = now.saturating_duration_since(*oldest);
                        let wait = SPEND_WINDOW
                            .saturating_sub(elapsed)
                            .max(Duration::from_millis(50));
                        return (
                            RateLimitDecision::Delay {
                                wait,
                                reason: "Tier 1 10-minute spend velocity cap",
                            },
                            None,
                        );
                    }
                    if inflight > 0 {
                        return (
                            RateLimitDecision::Delay {
                                wait: Duration::from_millis(50),
                                reason: "Tier 1 10-minute spend velocity cap (in-flight)",
                            },
                            None,
                        );
                    }
                }
                if reserve_inflight && cost_uc > 0 {
                    *inflight_map.entry(bucket_key.to_owned()).or_insert(0) += cost_uc;
                    reservation = Some(InflightSpendGuard {
                        spend_inflight: Arc::clone(&self.spend_inflight),
                        bucket_key: bucket_key.to_owned(),
                        cost_uc,
                    });
                }
            }
        }

        (RateLimitDecision::Allowed, reservation)
    }

    /// Acquire a concurrency permit (after waiting for any GCRA / spend cooldown
    /// without holding any semaphore permits during sleep).
    pub async fn acquire(
        &self,
        provider: &str,
        credential_slot: &str,
        estimated_tokens: u32,
        estimated_cost_usd: f64,
    ) -> RateLimitPermit {
        let id = provider.trim().to_ascii_lowercase();
        let bucket_key = format!("{id}:{credential_slot}");
        let reservation = loop {
            match self.check_and_maybe_reserve(
                &id,
                &bucket_key,
                estimated_tokens,
                estimated_cost_usd,
                true,
            ) {
                (RateLimitDecision::Allowed, guard) => break guard,
                (RateLimitDecision::Delay { wait, reason }, _) => {
                    tracing::debug!(
                        provider = %id,
                        wait_ms = wait.as_millis(),
                        reason,
                        "throttling outbound request via proactive GCRA limiter"
                    );
                    tokio::time::sleep(wait.min(Duration::from_secs(30))).await;
                }
            }
        };
        let sem = self
            .semaphores
            .read()
            .ok()
            .and_then(|g| g.get(&id).cloned());
        let permit = match sem {
            Some(sem) => sem.acquire_owned().await.ok(),
            None => None,
        };
        RateLimitPermit {
            _semaphore: permit,
            _inflight_spend: reservation,
        }
    }

    /// Record actual post-step USD spend into the sliding 10-minute window.
    pub fn record_spend(&self, provider: &str, credential_slot: &str, actual_usd: f64) {
        if !actual_usd.is_finite() || actual_usd <= 0.0 {
            return;
        }
        let bucket_key = format!("{}:{credential_slot}", provider.trim().to_ascii_lowercase());
        let uc = usd_to_uc(actual_usd);
        if uc == 0 {
            return;
        }
        let now = Instant::now();
        if let Ok(mut windows) = self.spend_windows.write() {
            let window = windows.entry(bucket_key).or_default();
            prune_window(window, now);
            window.push_back((now, uc));
        }
    }
}

fn prune_window(window: &mut VecDeque<(Instant, u64)>, now: Instant) {
    while let Some((ts, _)) = window.front() {
        if now.saturating_duration_since(*ts) >= SPEND_WINDOW {
            window.pop_front();
        } else {
            break;
        }
    }
}

fn usd_to_uc(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    let scaled = usd * MICRO_CENTS_PER_USD;
    if scaled >= 18_446_744_073_709_551_615.0 {
        return u64::MAX;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        scaled.round() as u64
    }
}

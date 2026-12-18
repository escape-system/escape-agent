//! Health score, token bucket, and hybrid multi-account selection trackers.

use crate::config::{HealthScoreConfig, TokenBucketConfig};
use std::collections::HashMap;

/// Per-account passive-recovery health score tracker.
#[derive(Debug, Clone)]
pub struct HealthScoreTracker {
    cfg: HealthScoreConfig,
    scores: HashMap<String, AccountHealth>,
}

#[derive(Debug, Clone, Copy)]
struct AccountHealth {
    score: f64,
    last_updated_ms: i64,
    consecutive_failures: u32,
}

impl HealthScoreTracker {
    /// Construct a tracker using [`HealthScoreConfig`].
    #[must_use]
    pub fn new(cfg: HealthScoreConfig) -> Self {
        Self {
            cfg,
            scores: HashMap::new(),
        }
    }

    /// Current recovered score for `key` at `now_ms`.
    #[allow(clippy::cast_precision_loss)]
    pub fn score(&mut self, key: &str, now_ms: i64) -> f64 {
        let entry = self.scores.entry(key.to_owned()).or_insert(AccountHealth {
            score: f64::from(self.cfg.initial),
            last_updated_ms: now_ms,
            consecutive_failures: 0,
        });
        let elapsed_hours = ((now_ms - entry.last_updated_ms).max(0) as f64) / 3_600_000.0;
        let recovered = elapsed_hours * f64::from(self.cfg.recovery_rate_per_hour);
        entry.score = (entry.score + recovered).clamp(0.0, f64::from(self.cfg.max_score));
        entry.last_updated_ms = now_ms;
        entry.score
    }

    /// Reward successful completion.
    pub fn record_success(&mut self, key: &str, now_ms: i64) {
        let current = self.score(key, now_ms);
        if let Some(entry) = self.scores.get_mut(key) {
            entry.score = (current + f64::from(self.cfg.success_reward))
                .clamp(0.0, f64::from(self.cfg.max_score));
            entry.consecutive_failures = 0;
            entry.last_updated_ms = now_ms;
        }
    }

    /// Penalize rate limit response and increment consecutive failures.
    pub fn record_rate_limit(&mut self, key: &str, now_ms: i64) -> u32 {
        let current = self.score(key, now_ms);
        let penalty = self.cfg.rate_limit_penalty;
        if let Some(entry) = self.scores.get_mut(key) {
            let delta = if penalty <= 0 { penalty } else { -penalty };
            entry.score = (current + f64::from(delta)).clamp(0.0, f64::from(self.cfg.max_score));
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            entry.last_updated_ms = now_ms;
            return entry.consecutive_failures;
        }
        1
    }

    /// Penalize non-429 failure.
    pub fn record_failure(&mut self, key: &str, now_ms: i64) -> u32 {
        let current = self.score(key, now_ms);
        let penalty = self.cfg.failure_penalty;
        if let Some(entry) = self.scores.get_mut(key) {
            let delta = if penalty <= 0 { penalty } else { -penalty };
            entry.score = (current + f64::from(delta)).clamp(0.0, f64::from(self.cfg.max_score));
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            entry.last_updated_ms = now_ms;
            return entry.consecutive_failures;
        }
        1
    }

    /// Number of consecutive failures recorded on `key`.
    #[must_use]
    pub fn consecutive_failures(&self, key: &str) -> u32 {
        self.scores.get(key).map_or(0, |e| e.consecutive_failures)
    }

    /// Return `true` when score meets or exceeds `min_usable`.
    pub fn is_usable(&mut self, key: &str, now_ms: i64) -> bool {
        self.score(key, now_ms) >= f64::from(self.cfg.min_usable)
    }

    /// Migrate health score state when an account's refresh token (and `token_hash`) rotates.
    pub fn rename_key(&mut self, old_key: &str, new_key: &str) {
        if old_key != new_key
            && let Some(entry) = self.scores.remove(old_key)
        {
            self.scores.entry(new_key.to_owned()).or_insert(entry);
        }
    }
}

/// Per-account client-side Token Bucket throttling tracker.
#[derive(Debug, Clone)]
pub struct TokenBucketTracker {
    cfg: TokenBucketConfig,
    buckets: HashMap<String, BucketState>,
}

#[derive(Debug, Clone, Copy)]
struct BucketState {
    tokens: f64,
    last_refill_ms: i64,
}

impl TokenBucketTracker {
    /// Construct a token bucket tracker using [`TokenBucketConfig`].
    #[must_use]
    pub fn new(cfg: TokenBucketConfig) -> Self {
        Self {
            cfg,
            buckets: HashMap::new(),
        }
    }

    /// Available tokens for `key` after passive refill up to `now_ms`.
    #[allow(clippy::cast_precision_loss)]
    pub fn available(&mut self, key: &str, now_ms: i64) -> f64 {
        let max_tokens = f64::from(self.cfg.max_tokens);
        let initial = f64::from(self.cfg.initial_tokens).min(max_tokens);
        let entry = self.buckets.entry(key.to_owned()).or_insert(BucketState {
            tokens: initial,
            last_refill_ms: now_ms,
        });
        let elapsed_min = ((now_ms - entry.last_refill_ms).max(0) as f64) / 60_000.0;
        let refilled = elapsed_min * self.cfg.regeneration_rate_per_minute;
        entry.tokens = (entry.tokens + refilled).min(max_tokens);
        entry.last_refill_ms = now_ms;
        entry.tokens
    }

    /// Consume 1 token if available; returns `true` if a token was consumed.
    pub fn try_consume(&mut self, key: &str, now_ms: i64) -> bool {
        let avail = self.available(key, now_ms);
        if avail < 1.0 {
            return false;
        }
        if let Some(entry) = self.buckets.get_mut(key) {
            entry.tokens = (avail - 1.0).max(0.0);
        }
        true
    }

    /// Refund 1 token when an upstream attempt never consumed quota (e.g. transport error).
    pub fn refund(&mut self, key: &str, now_ms: i64) {
        let avail = self.available(key, now_ms);
        let max_tokens = f64::from(self.cfg.max_tokens);
        if let Some(entry) = self.buckets.get_mut(key) {
            entry.tokens = (avail + 1.0).min(max_tokens);
        }
    }

    /// Migrate bucket tokens when an account's refresh token (and `token_hash`) rotates.
    pub fn rename_key(&mut self, old_key: &str, new_key: &str) {
        if old_key != new_key
            && let Some(entry) = self.buckets.remove(old_key)
        {
            self.buckets.entry(new_key.to_owned()).or_insert(entry);
        }
    }
}

/// Candidate input for hybrid account scoring.
#[derive(Debug, Clone, Copy)]
pub struct HybridCandidate<'a> {
    /// Candidate pool index.
    pub index: usize,
    /// Stable account tracking key (`token_hash`).
    pub key: &'a str,
    /// Timestamp when this account was last used (epoch ms).
    pub last_used_ms: i64,
    /// Whether this candidate is the currently sticky index.
    pub is_sticky: bool,
}

/// Select the highest-scoring eligible candidate using Health Score + Token Bucket + LRU.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn select_hybrid_account(
    candidates: &[HybridCandidate<'_>],
    health: &mut HealthScoreTracker,
    buckets: &mut TokenBucketTracker,
    max_health: i32,
    max_tokens: u32,
    now_ms: i64,
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }

    let max_h = f64::from(max_health.max(1));
    let max_t = f64::from(max_tokens.max(1));

    let mut best_idx = None;
    let mut best_score = f64::NEG_INFINITY;

    for cand in candidates {
        let h_norm = health.score(cand.key, now_ms) / max_h;
        let t_norm = buckets.available(cand.key, now_ms) / max_t;
        let idle_hours = ((now_ms - cand.last_used_ms).max(0) as f64) / 3_600_000.0;
        let lru_bonus = (idle_hours / 24.0).min(1.0);
        let sticky_bonus = if cand.is_sticky { 0.05 } else { 0.0 };
        let token_gate_penalty = if buckets.available(cand.key, now_ms) < 1.0 {
            -1.0
        } else {
            0.0
        };

        let composite = (h_norm * 0.55)
            + (t_norm * 0.30)
            + (lru_bonus * 0.15)
            + sticky_bonus
            + token_gate_penalty;
        if composite > best_score {
            best_score = composite;
            best_idx = Some(cand.index);
        }
    }

    best_idx
}

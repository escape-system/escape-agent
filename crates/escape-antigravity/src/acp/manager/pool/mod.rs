//! ToS-safe multi-profile Antigravity ACP pool.
//!
//! Each profile owns an isolated [`AntigravityProfile`] directory
//! (`--gemini-dir` + `--app-data-dir`) where the official `agy` binary keeps
//! its own OAuth credentials cleanly separated. Switching or rotating profiles
//! restarts the live ACP subprocess under the selected profile directory
//! without extracting or replaying OAuth tokens outside `agy`.

mod state;

#[cfg(test)]
mod tests;

pub(super) use state::{AcpPoolState, PersistedProfileRecord};

use super::super::error::{AcpError, Result};
use super::super::outcome::TurnFailureKind;
use super::super::profile::{AntigravityAuthConfig, AntigravityAuthMethod, AntigravityProfile};
use super::super::usage::AntigravityUsageReport;
use super::AntigravityAcpManager;
use super::types::{AcpManagerEvent, AcpProfileSnapshot};
use state::{ProfileCooldown, min_remaining_pct, now_epoch_ms, sanitize_profile_id};

const QUOTA_COOLDOWN_MS: i64 = 15 * 60 * 1_000;
const RATE_LIMIT_COOLDOWN_MS: i64 = 2 * 60 * 1_000;

impl AntigravityAcpManager {
    fn pool_read(&self) -> std::sync::RwLockReadGuard<'_, AcpPoolState> {
        self.pool
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn pool_write(&self) -> std::sync::RwLockWriteGuard<'_, AcpPoolState> {
        self.pool
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Current active profile id in the ACP multi-profile pool.
    #[must_use]
    pub fn active_profile_id(&self) -> String {
        self.pool_read().active_profile_id.clone()
    }

    /// Snapshot list of all configured isolated ACP profiles and their health.
    #[must_use]
    pub fn list_profiles(&self) -> Vec<AcpProfileSnapshot> {
        self.pool_read().snapshots(&self.config.state_dir)
    }

    /// Key-health summary of isolated ACP profiles (no secrets ever included).
    #[must_use]
    pub(in crate::acp) fn pool_health_provider(
        &self,
        now_ms: i64,
    ) -> escape_tools::key_health::KeyHealthProvider {
        let mut profiles = self.list_profiles();
        profiles.sort_by(|a, b| b.active.cmp(&a.active).then_with(|| a.id.cmp(&b.id)));
        let keys = profiles
            .into_iter()
            .map(|snap| {
                let cooling_down = snap.cooldown_until_ms.is_some_and(|until| until > now_ms);
                let limited = cooling_down || !snap.signed_in;
                let kind = if cooling_down {
                    snap.cooldown_reason
                } else if !snap.signed_in {
                    Some("auth_required".to_owned())
                } else {
                    None
                };
                escape_tools::key_health::KeyHealthKey {
                    credential_id: Some(snap.id.clone()),
                    label: snap.label.or(Some(snap.id)),
                    active: snap.active,
                    limited,
                    cooldown_until_ms: cooling_down.then_some(snap.cooldown_until_ms).flatten(),
                    kind,
                    failures: (cooling_down && snap.failures > 0).then_some(snap.failures),
                    source: Some("acp-profile".to_owned()),
                }
            })
            .collect();
        escape_tools::key_health::KeyHealthProvider {
            provider_id: escape_types::ANTIGRAVITY_ACP_PROVIDER_ID.to_owned(),
            keys,
        }
    }

    pub(super) fn sync_active_profile_auth(
        &self,
        cfg: &AntigravityAuthConfig,
        api_key_ready: bool,
    ) {
        let mut pool = self.pool_write();
        let active_id = pool.active_profile_id.clone();
        if let Some(rec) = pool.records.iter_mut().find(|r| r.id == active_id) {
            rec.auth_method = cfg.auth_method;
            cfg.gcp_project.trim().clone_into(&mut rec.gcp_project);
            cfg.gcp_location.trim().clone_into(&mut rec.gcp_location);
        }
        pool.api_key_ready.insert(active_id, api_key_ready);
        let _ = pool.save();
    }

    pub(super) fn record_active_profile_usage(&self, report: &AntigravityUsageReport) {
        let active_id = self.active_profile_id();
        self.record_profile_usage(&active_id, report);
    }

    /// Adds (or updates the label of) an isolated profile in the ACP account pool.
    pub fn add_profile(
        &self,
        id: &str,
        label: Option<&str>,
        auth_method: Option<AntigravityAuthMethod>,
    ) -> Result<Vec<AcpProfileSnapshot>> {
        let clean_id = sanitize_profile_id(id)?;
        let clean_label = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        {
            let mut pool = self.pool_write();
            if let Some(existing) = pool.records.iter_mut().find(|r| r.id == clean_id) {
                if clean_label.is_some() {
                    existing.label = clean_label;
                }
                if let Some(method) = auth_method {
                    existing.auth_method = method;
                }
            } else {
                pool.records.push(PersistedProfileRecord {
                    id: clean_id.clone(),
                    label: clean_label,
                    auth_method: auth_method.unwrap_or(AntigravityAuthMethod::OAuthPersonal),
                    ..PersistedProfileRecord::default()
                });
            }
            pool.save()?;
        }
        Ok(self.list_profiles())
    }

    pub(super) fn guard_no_active_turns(&self, action: &str) -> Result<()> {
        if self.shared.has_active_turns() {
            return Err(AcpError::InvalidParams(format!(
                "cannot {action} while another ACP turn is active"
            )));
        }
        Ok(())
    }

    /// Switches the active ACP profile, cleanly restarting any running `agy` subprocess.
    pub async fn select_profile(&self, id: &str) -> Result<Vec<AcpProfileSnapshot>> {
        self.switch_profile_with_reason(id, "selected").await?;
        Ok(self.list_profiles())
    }

    async fn switch_profile_with_reason(&self, id: &str, reason: &str) -> Result<String> {
        let _prompt_guard = self.prompt_lock.lock().await;
        let _switch_guard = self.switch_lock.lock().await;
        self.guard_no_active_turns("switch ACP profile")?;
        self.switch_profile_locked(id, reason).await
    }

    /// Switches profiles while the caller holds `switch_lock` (and `prompt_lock` when serialized).
    pub(super) async fn switch_profile_locked(&self, id: &str, reason: &str) -> Result<String> {
        let clean_id = sanitize_profile_id(id)?;
        let (auth_method, gcp_project, gcp_location) = {
            let pool = self.pool_read();
            pool.records
                .iter()
                .find(|r| r.id == clean_id)
                .map(|r| (r.auth_method, r.gcp_project.clone(), r.gcp_location.clone()))
                .ok_or_else(|| {
                    AcpError::InvalidParams(format!("unknown ACP profile '{clean_id}'"))
                })?
        };
        if self.active_profile_id() == clean_id {
            return Ok(clean_id);
        }
        self.shutdown().await;
        {
            let next_profile = AntigravityProfile::for_instance(&self.config.state_dir, &clean_id);
            *self
                .profile
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = next_profile;
            self.discovered_models
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            let mut pool = self.pool_write();
            pool.active_profile_id.clone_from(&clean_id);
            pool.save()?;
        }
        {
            let mut auth = self.auth_config.write().await;
            *auth = AntigravityAuthConfig {
                auth_method,
                gcp_project,
                gcp_location,
                ..AntigravityAuthConfig::default()
            };
        }
        let cached_usage = {
            let pool = self.pool_read();
            pool.usages.get(&clean_id).cloned()
        };
        *self.latest_usage.write().await = cached_usage;
        self.shared.emit(AcpManagerEvent::ProfileSwitched {
            profile_id: clean_id.clone(),
            reason: reason.to_owned(),
        });
        Ok(clean_id)
    }

    /// Removes a secondary ACP profile from the pool registry.
    pub async fn remove_profile(&self, id: &str) -> Result<Vec<AcpProfileSnapshot>> {
        let _prompt_guard = self.prompt_lock.lock().await;
        let _switch_guard = self.switch_lock.lock().await;
        let clean_id = sanitize_profile_id(id)?;
        let (was_active, fallback) = {
            let pool = self.pool_read();
            if pool.records.len() <= 1 {
                return Err(AcpError::InvalidParams(
                    "cannot remove the last remaining ACP profile".to_owned(),
                ));
            }
            if !pool.records.iter().any(|r| r.id == clean_id) {
                return Err(AcpError::InvalidParams(format!(
                    "unknown ACP profile '{clean_id}'"
                )));
            }
            let was_active = pool.active_profile_id == clean_id;
            let fallback = pool
                .records
                .iter()
                .find(|r| r.id != clean_id)
                .map_or_else(|| "default".to_owned(), |r| r.id.clone());
            (was_active, fallback)
        };
        if was_active {
            self.guard_no_active_turns("remove the active ACP profile")?;
            let _ = self
                .switch_profile_locked(&fallback, "profile_removed")
                .await?;
        }
        let remaining_usages = {
            let mut pool = self.pool_write();
            pool.records.retain(|r| r.id != clean_id);
            pool.cooldowns.remove(&clean_id);
            pool.usages.remove(&clean_id);
            pool.api_key_ready.remove(&clean_id);
            pool.save()?;
            pool.usages.clone()
        };
        super::usage_ops::save_usage_cache(&self.config.state_dir, &remaining_usages);
        Ok(self.list_profiles())
    }

    /// Marks `turn_profile_id` cooling down on quota/rate-limit/validation failure
    /// and switches away if `turn_profile_id` is still active and a healthier profile exists.
    ///
    /// Lock order: when `serialize_prompts` is enabled, callers (`send_prompt`)
    /// already hold `prompt_lock`, so this method acquires only `switch_lock`.
    /// When concurrent prompts are enabled (`!serialize_prompts`) and sibling
    /// turns are still active, cooldown is recorded without tearing down the live
    /// runtime underneath those sibling prompts.
    pub(super) async fn handle_turn_failure_rotation(
        &self,
        turn_profile_id: &str,
        kind: TurnFailureKind,
        reset_at: Option<&str>,
    ) -> Option<String> {
        let (default_duration_ms, reason) = match kind {
            TurnFailureKind::QuotaExhausted => (QUOTA_COOLDOWN_MS, "quota_exhausted"),
            TurnFailureKind::RateLimited => (RATE_LIMIT_COOLDOWN_MS, "rate_limited"),
            TurnFailureKind::ValidationRequired => (QUOTA_COOLDOWN_MS, "validation_required"),
            _ => return None,
        };
        let now = now_epoch_ms();
        let duration_ms = reset_at
            .and_then(super::super::outcome::parse_rfc3339_utc_ms)
            .map(|reset_ms| reset_ms.saturating_sub(now))
            .filter(|&delta| delta > 0)
            .map_or(default_duration_ms, |delta| {
                delta.clamp(60_000, 24 * 60 * 60 * 1_000)
            });
        let still_active = {
            let mut pool = self.pool_write();
            let failures = pool
                .cooldowns
                .get(turn_profile_id)
                .map_or(1, |c| c.failures.saturating_add(1));
            pool.cooldowns.insert(
                turn_profile_id.to_owned(),
                ProfileCooldown {
                    until_ms: now.saturating_add(duration_ms),
                    reason: reason.to_owned(),
                    failures,
                },
            );
            pool.active_profile_id == turn_profile_id
        };
        if !still_active {
            return None;
        }
        let _switch_guard = self.switch_lock.lock().await;
        if self.shared.has_active_turns() {
            tracing::info!(
                profile = %turn_profile_id,
                reason,
                "recorded ACP profile cooldown while sibling turns are active; deferring runtime switch"
            );
            return None;
        }
        self.rotate_profile_locked(reason).await.ok().flatten()
    }

    /// Rotates to the next healthy, signed-in profile in the ACP pool.
    pub async fn rotate_profile(&self, reason: &str) -> Result<Option<String>> {
        let _prompt_guard = self.prompt_lock.lock().await;
        let _switch_guard = self.switch_lock.lock().await;
        self.guard_no_active_turns("rotate ACP profile")?;
        self.rotate_profile_locked(reason).await
    }

    async fn rotate_profile_locked(&self, reason: &str) -> Result<Option<String>> {
        let candidate = {
            let pool = self.pool_read();
            let now = now_epoch_ms();
            let active_id = &pool.active_profile_id;
            let mut healthy: Vec<AcpProfileSnapshot> = pool
                .records
                .iter()
                .filter(|r| r.id != *active_id)
                .map(|r| pool.snapshot_of(&self.config.state_dir, r, now))
                .filter(|snap| snap.signed_in && snap.cooldown_until_ms.is_none())
                .collect();
            healthy.sort_by(|a, b| {
                let left_rem = min_remaining_pct(a.usage.as_ref());
                let right_rem = min_remaining_pct(b.usage.as_ref());
                right_rem
                    .partial_cmp(&left_rem)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.id.cmp(&b.id))
            });
            healthy.into_iter().next().map(|snap| snap.id)
        };
        let Some(next_id) = candidate else {
            return Ok(None);
        };
        let switched = self.switch_profile_locked(&next_id, reason).await?;
        Ok(Some(switched))
    }
}

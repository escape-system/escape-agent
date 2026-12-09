//! ToS-safe multi-profile Antigravity ACP pool.
//!
//! Each profile owns an isolated [`AntigravityProfile`] directory
//! (`--gemini-dir` + `--app-data-dir`) where the official `agy` binary keeps
//! its own OAuth credentials cleanly separated. Switching or rotating profiles
//! restarts the live ACP subprocess under the selected profile directory
//! without extracting or replaying OAuth tokens outside `agy`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::super::error::{AcpError, Result};
use super::super::outcome::TurnFailureKind;
use super::super::profile::{AntigravityAuthConfig, AntigravityAuthMethod, AntigravityProfile};
use super::super::usage::AntigravityUsageReport;
use super::AntigravityAcpManager;
use super::types::{AcpManagerEvent, AcpProfileSnapshot};

const REGISTRY_FILE: &str = "acp-profiles.json";
const QUOTA_COOLDOWN_MS: i64 = 15 * 60 * 1_000;
const RATE_LIMIT_COOLDOWN_MS: i64 = 2 * 60 * 1_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedProfileRecord {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default)]
    auth_method: AntigravityAuthMethod,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPoolRegistry {
    active_profile_id: String,
    profiles: Vec<PersistedProfileRecord>,
}

#[derive(Debug, Clone)]
struct ProfileCooldown {
    until_ms: i64,
    reason: String,
    failures: u32,
}

#[derive(Debug)]
pub(super) struct AcpPoolState {
    registry_path: PathBuf,
    pub(super) active_profile_id: String,
    records: Vec<PersistedProfileRecord>,
    cooldowns: HashMap<String, ProfileCooldown>,
    usages: HashMap<String, AntigravityUsageReport>,
    api_key_ready: HashMap<String, bool>,
}

fn now_epoch_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

fn sanitize_profile_id(raw: &str) -> Result<String> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty()
        || id.len() > 32
        || !id.bytes().enumerate().all(|(idx, b)| {
            if idx == 0 {
                b.is_ascii_alphanumeric()
            } else {
                b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
            }
        })
    {
        return Err(AcpError::InvalidParams(
            "ACP profile id must be 1..=32 ASCII alphanumeric characters (or `-`/`_`)".to_owned(),
        ));
    }
    Ok(id)
}

impl AcpPoolState {
    pub(super) fn load(state_dir: &Path, default_profile_id: &str) -> Self {
        let fallback_id =
            sanitize_profile_id(default_profile_id).unwrap_or_else(|_| "default".to_owned());
        let registry_path = state_dir.join(REGISTRY_FILE);
        if let Ok(raw) = std::fs::read_to_string(&registry_path)
            && let Ok(mut parsed) = serde_json::from_str::<PersistedPoolRegistry>(&raw)
            && !parsed.profiles.is_empty()
        {
            if !parsed
                .profiles
                .iter()
                .any(|p| p.id == parsed.active_profile_id)
            {
                parsed.active_profile_id.clone_from(&parsed.profiles[0].id);
            }
            return Self {
                registry_path,
                active_profile_id: parsed.active_profile_id,
                records: parsed.profiles,
                cooldowns: HashMap::new(),
                usages: HashMap::new(),
                api_key_ready: HashMap::new(),
            };
        }
        let records = vec![PersistedProfileRecord {
            id: fallback_id.clone(),
            label: (fallback_id == "default").then(|| "Default".to_owned()),
            auth_method: AntigravityAuthMethod::OAuthPersonal,
        }];
        Self {
            registry_path,
            active_profile_id: fallback_id,
            records,
            cooldowns: HashMap::new(),
            usages: HashMap::new(),
            api_key_ready: HashMap::new(),
        }
    }

    fn save(&self) -> Result<()> {
        if let Some(parent) = self.registry_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let payload = PersistedPoolRegistry {
            active_profile_id: self.active_profile_id.clone(),
            profiles: self.records.clone(),
        };
        let encoded = serde_json::to_string_pretty(&payload)?;
        std::fs::write(&self.registry_path, format!("{encoded}\n"))?;
        Ok(())
    }

    fn snapshot_of(
        &self,
        state_dir: &Path,
        rec: &PersistedProfileRecord,
        now: i64,
    ) -> AcpProfileSnapshot {
        let profile = AntigravityProfile::for_instance(state_dir, &rec.id);
        let signed_in = if rec.auth_method.uses_browser() {
            profile.token_path.is_file()
        } else {
            self.api_key_ready.get(&rec.id).copied().unwrap_or(false)
        };
        let active_cooldown = self.cooldowns.get(&rec.id).filter(|cd| cd.until_ms > now);
        AcpProfileSnapshot {
            id: rec.id.clone(),
            label: rec.label.clone(),
            active: rec.id == self.active_profile_id,
            signed_in,
            auth_method: rec.auth_method,
            cooldown_until_ms: active_cooldown.map(|c| c.until_ms),
            cooldown_reason: active_cooldown.map(|c| c.reason.clone()),
            failures: active_cooldown.map_or(0, |c| c.failures),
            usage: self.usages.get(&rec.id).cloned(),
        }
    }

    fn snapshots(&self, state_dir: &Path) -> Vec<AcpProfileSnapshot> {
        let now = now_epoch_ms();
        self.records
            .iter()
            .map(|rec| self.snapshot_of(state_dir, rec, now))
            .collect()
    }
}

impl AntigravityAcpManager {
    /// Current active profile id in the ACP multi-profile pool.
    #[must_use]
    pub fn active_profile_id(&self) -> String {
        self.pool
            .read()
            .expect("acp pool lock")
            .active_profile_id
            .clone()
    }

    /// Snapshot list of all configured isolated ACP profiles and their health.
    #[must_use]
    pub fn list_profiles(&self) -> Vec<AcpProfileSnapshot> {
        self.pool
            .read()
            .expect("acp pool lock")
            .snapshots(&self.config.state_dir)
    }

    pub(super) fn sync_active_profile_auth(
        &self,
        cfg: &AntigravityAuthConfig,
        api_key_ready: bool,
    ) {
        let mut pool = self.pool.write().expect("acp pool lock");
        let active_id = pool.active_profile_id.clone();
        if let Some(rec) = pool.records.iter_mut().find(|r| r.id == active_id) {
            rec.auth_method = cfg.auth_method;
        }
        pool.api_key_ready.insert(active_id, api_key_ready);
        let _ = pool.save();
    }

    pub(super) fn record_active_profile_usage(&self, report: &AntigravityUsageReport) {
        let mut pool = self.pool.write().expect("acp pool lock");
        let active_id = pool.active_profile_id.clone();
        pool.usages.insert(active_id, report.clone());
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
            let mut pool = self.pool.write().expect("acp pool lock");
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
                });
            }
            pool.save()?;
        }
        Ok(self.list_profiles())
    }

    /// Switches the active ACP profile, cleanly restarting any running `agy` subprocess.
    pub async fn select_profile(&self, id: &str) -> Result<Vec<AcpProfileSnapshot>> {
        self.switch_profile_with_reason(id, "selected").await?;
        Ok(self.list_profiles())
    }

    async fn switch_profile_with_reason(&self, id: &str, reason: &str) -> Result<String> {
        let _switch_guard = self.switch_lock.lock().await;
        let clean_id = sanitize_profile_id(id)?;
        let auth_method = {
            let pool = self.pool.read().expect("acp pool lock");
            pool.records
                .iter()
                .find(|r| r.id == clean_id)
                .map(|r| r.auth_method)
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
            *self.profile.write().expect("acp profile lock") = next_profile;
            let mut pool = self.pool.write().expect("acp pool lock");
            pool.active_profile_id.clone_from(&clean_id);
            pool.save()?;
        }
        {
            let mut auth = self.auth_config.write().await;
            *auth = AntigravityAuthConfig {
                auth_method,
                ..AntigravityAuthConfig::default()
            };
        }
        let cached_usage = {
            let pool = self.pool.read().expect("acp pool lock");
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
        let clean_id = sanitize_profile_id(id)?;
        let was_active = {
            let pool = self.pool.read().expect("acp pool lock");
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
            pool.active_profile_id == clean_id
        };
        if was_active {
            let fallback = self
                .pool
                .read()
                .expect("acp pool lock")
                .records
                .iter()
                .find(|r| r.id != clean_id)
                .map_or_else(|| "default".to_owned(), |r| r.id.clone());
            let _ = self
                .switch_profile_with_reason(&fallback, "profile_removed")
                .await?;
        }
        {
            let mut pool = self.pool.write().expect("acp pool lock");
            pool.records.retain(|r| r.id != clean_id);
            pool.cooldowns.remove(&clean_id);
            pool.usages.remove(&clean_id);
            pool.api_key_ready.remove(&clean_id);
            pool.save()?;
        }
        Ok(self.list_profiles())
    }

    /// Marks the active profile cooling down on quota/rate-limit/validation failure
    /// and switches to the healthiest signed-in alternate profile when available.
    pub(super) async fn handle_turn_failure_rotation(
        &self,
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
        {
            let mut pool = self.pool.write().expect("acp pool lock");
            let active_id = pool.active_profile_id.clone();
            let failures = pool
                .cooldowns
                .get(&active_id)
                .map_or(1, |c| c.failures.saturating_add(1));
            pool.cooldowns.insert(
                active_id,
                ProfileCooldown {
                    until_ms: now.saturating_add(duration_ms),
                    reason: reason.to_owned(),
                    failures,
                },
            );
        }
        self.rotate_profile(reason).await.ok().flatten()
    }

    /// Rotates to the next healthy, signed-in profile in the ACP pool.
    pub async fn rotate_profile(&self, reason: &str) -> Result<Option<String>> {
        let candidate = {
            let pool = self.pool.read().expect("acp pool lock");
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
        let switched = self.switch_profile_with_reason(&next_id, reason).await?;
        Ok(Some(switched))
    }
}

fn min_remaining_pct(usage: Option<&AntigravityUsageReport>) -> f64 {
    usage
        .and_then(|u| {
            u.windows
                .iter()
                .map(|w| (100.0 - w.used_percent).clamp(0.0, 100.0))
                .reduce(f64::min)
        })
        .unwrap_or(100.0)
}

#[cfg(test)]
mod tests {
    use super::super::super::outcome::epoch_ms_to_rfc3339;
    use super::super::types::AntigravityAcpConfig;
    use super::*;

    #[tokio::test]
    async fn switch_profile_resets_auth_secrets_and_rotation_uses_reset_at_and_validation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager =
            AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));

        manager
            .add_profile(
                "work",
                Some("Work"),
                Some(AntigravityAuthMethod::GeminiApiKey),
            )
            .expect("create secondary profile");

        manager
            .configure_auth(
                AntigravityAuthConfig {
                    auth_method: AntigravityAuthMethod::OAuthBusiness,
                    gcp_project: "proj-1".to_owned(),
                    gcp_location: "us-central1".to_owned(),
                    ..AntigravityAuthConfig::default()
                }
                .with_api_key("secret-key-default"),
            )
            .await
            .expect("configure auth");

        // Prepare valid token on secondary profile so rotation can target it.
        let work_profile = AntigravityProfile::for_instance(dir.path(), "work");
        std::fs::create_dir_all(&work_profile.acp_dir).expect("work dir");
        std::fs::write(&work_profile.token_path, "{}").expect("work token");
        manager
            .add_profile("work", None, Some(AntigravityAuthMethod::OAuthPersonal))
            .expect("set work oauth");

        // Trigger ValidationRequired cooldown with explicit reset_at 5 minutes in the future.
        let reset_at = epoch_ms_to_rfc3339(now_epoch_ms() + 5 * 60 * 1_000).expect("rfc3339");
        let rotated = manager
            .handle_turn_failure_rotation(TurnFailureKind::ValidationRequired, Some(&reset_at))
            .await;
        assert_eq!(rotated.as_deref(), Some("work"));

        // Verify previous auth secrets & GCP project/location did not bleed onto switched profile.
        let auth = manager.auth_config.read().await;
        assert_eq!(auth.auth_method, AntigravityAuthMethod::OAuthPersonal);
        assert!(auth.api_key.is_empty());
        assert!(auth.gcp_project.is_empty());
        assert!(auth.gcp_location.is_empty());
        drop(auth);

        // Verify cooldown on `default` recorded reason & failure count & future cooldown window.
        let snaps = manager.list_profiles();
        let default_snap = snaps.iter().find(|p| p.id == "default").expect("default");
        assert_eq!(
            default_snap.cooldown_reason.as_deref(),
            Some("validation_required")
        );
        assert_eq!(default_snap.failures, 1);
        assert!(default_snap.cooldown_until_ms.is_some());

        // Verify `session_meta` emits upstream `_meta.antigravity.systemPrompt.append` shape.
        let meta = AntigravityProfile::session_meta(Some("Be concise"), true).expect("meta");
        assert_eq!(meta["antigravity"]["systemPrompt"]["append"], "Be concise");
        assert!(meta.get("systemPromptAppend").is_none());
    }
}

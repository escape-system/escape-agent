//! Persisted ACP pool registry state, profile id validation, and snapshot assembly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::super::super::error::{AcpError, Result};
use super::super::super::profile::{AntigravityAuthMethod, AntigravityProfile};
use super::super::super::usage::AntigravityUsageReport;
use super::super::types::AcpProfileSnapshot;

const REGISTRY_FILE: &str = "acp-profiles.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in super::super) struct PersistedProfileRecord {
    pub(in super::super) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in super::super) label: Option<String>,
    #[serde(default)]
    pub(in super::super) auth_method: AntigravityAuthMethod,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(in super::super) gcp_project: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(in super::super) gcp_location: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedPoolRegistry {
    active_profile_id: String,
    profiles: Vec<PersistedProfileRecord>,
}

#[derive(Debug, Clone)]
pub(super) struct ProfileCooldown {
    pub(super) until_ms: i64,
    pub(super) reason: String,
    pub(super) failures: u32,
}

#[derive(Debug)]
pub(in super::super) struct AcpPoolState {
    registry_path: PathBuf,
    pub(in super::super) active_profile_id: String,
    pub(in super::super) records: Vec<PersistedProfileRecord>,
    pub(super) cooldowns: HashMap<String, ProfileCooldown>,
    pub(in super::super) usages: HashMap<String, AntigravityUsageReport>,
    pub(in super::super) api_key_ready: HashMap<String, bool>,
}

pub(super) fn now_epoch_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

pub(super) fn sanitize_profile_id(raw: &str) -> Result<String> {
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
    pub(in super::super) fn load(state_dir: &Path, default_profile_id: &str) -> Self {
        let fallback_id =
            sanitize_profile_id(default_profile_id).unwrap_or_else(|_| "default".to_owned());
        let cached_usages = super::super::usage_ops::load_usage_cache(state_dir);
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
                usages: cached_usages,
                api_key_ready: HashMap::new(),
            };
        }
        let records = vec![PersistedProfileRecord {
            id: fallback_id.clone(),
            label: (fallback_id == "default").then(|| "Default".to_owned()),
            auth_method: AntigravityAuthMethod::OAuthPersonal,
            ..PersistedProfileRecord::default()
        }];
        Self {
            registry_path,
            active_profile_id: fallback_id,
            records,
            cooldowns: HashMap::new(),
            usages: cached_usages,
            api_key_ready: HashMap::new(),
        }
    }

    pub(super) fn save(&self) -> Result<()> {
        if let Some(parent) = self.registry_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let payload = PersistedPoolRegistry {
            active_profile_id: self.active_profile_id.clone(),
            profiles: self.records.clone(),
        };
        let encoded = serde_json::to_string_pretty(&payload)?;
        crate::storage::write_private_atomic(
            &self.registry_path,
            format!("{encoded}\n").as_bytes(),
        )?;
        Ok(())
    }

    pub(super) fn snapshot_of(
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
                || (rec.auth_method == AntigravityAuthMethod::AgentPlatform
                    && !rec.gcp_project.trim().is_empty()
                    && !rec.gcp_location.trim().is_empty())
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

    pub(super) fn snapshots(&self, state_dir: &Path) -> Vec<AcpProfileSnapshot> {
        let now = now_epoch_ms();
        self.records
            .iter()
            .map(|rec| self.snapshot_of(state_dir, rec, now))
            .collect()
    }
}

pub(super) fn min_remaining_pct(usage: Option<&AntigravityUsageReport>) -> f64 {
    usage
        .and_then(|u| {
            u.windows
                .iter()
                .map(|w| (100.0 - w.used_percent).clamp(0.0, 100.0))
                .reduce(f64::min)
        })
        .unwrap_or(100.0)
}

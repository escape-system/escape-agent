//! Persisted usage cache and pool-wide `agy usage --json` refresh across
//! isolated Antigravity ACP profiles.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::super::error::Result;
use super::super::profile::AntigravityProfile;
use super::super::usage::{AntigravityUsageReport, probe_usage};
use super::AntigravityAcpManager;
use super::types::AcpManagerEvent;

const USAGE_CACHE_FILE: &str = "acp-usage-cache.json";

pub(super) fn usage_cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join(USAGE_CACHE_FILE)
}

pub(super) fn load_usage_cache(state_dir: &Path) -> HashMap<String, AntigravityUsageReport> {
    let path = usage_cache_path(state_dir);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub(super) fn save_usage_cache(state_dir: &Path, usages: &HashMap<String, AntigravityUsageReport>) {
    let path = usage_cache_path(state_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(encoded) = serde_json::to_string_pretty(usages) {
        let _ = crate::storage::write_private_atomic(&path, format!("{encoded}\n").as_bytes());
    }
}

impl AntigravityAcpManager {
    pub(super) fn record_profile_usage(&self, profile_id: &str, report: &AntigravityUsageReport) {
        let snapshot = {
            let mut pool = self
                .pool
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pool.usages.insert(profile_id.to_owned(), report.clone());
            pool.usages.clone()
        };
        save_usage_cache(&self.config.state_dir, &snapshot);
    }

    pub(super) fn record_profile_usage_checked(
        &self,
        profile_id: &str,
        expected_method: super::super::profile::AntigravityAuthMethod,
        require_signed_in: bool,
        report: &AntigravityUsageReport,
    ) -> bool {
        let prof = AntigravityProfile::for_instance(&self.config.state_dir, profile_id);
        let token_present = expected_method.uses_browser() && prof.token_path.is_file();
        let snapshot = {
            let mut pool = self
                .pool
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(rec) = pool.records.iter().find(|r| r.id == profile_id) else {
                return false;
            };
            if rec.auth_method != expected_method {
                return false;
            }
            if require_signed_in {
                let still_signed_in = if expected_method.uses_browser() {
                    token_present
                } else {
                    pool.api_key_ready.get(profile_id).copied().unwrap_or(false)
                        || (expected_method
                            == super::super::profile::AntigravityAuthMethod::AgentPlatform
                            && !rec.gcp_project.trim().is_empty()
                            && !rec.gcp_location.trim().is_empty())
                };
                if !still_signed_in {
                    return false;
                }
            }
            pool.usages.insert(profile_id.to_owned(), report.clone());
            pool.usages.clone()
        };
        save_usage_cache(&self.config.state_dir, &snapshot);
        true
    }

    pub(super) fn clear_active_profile_usage(&self) {
        let snapshot = {
            let mut pool = self
                .pool
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let active_id = pool.active_profile_id.clone();
            pool.usages.remove(&active_id);
            pool.api_key_ready.insert(active_id, false);
            pool.usages.clone()
        };
        save_usage_cache(&self.config.state_dir, &snapshot);
    }

    /// Refreshes quota usage across all signed-in OAuth ACP profiles and the active profile.
    pub async fn refresh_all_usage(&self) -> Result<AntigravityUsageReport> {
        let runtime = self.resolve_runtime().await?;
        let active_auth = self.auth_config.read().await.clone();
        let active_id = self.active_profile_id();
        let targets: Vec<(String, super::super::profile::AntigravityAuthMethod, bool)> = {
            let pool = self
                .pool
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pool.records
                .iter()
                .filter_map(|rec| {
                    let prof = AntigravityProfile::for_instance(&self.config.state_dir, &rec.id);
                    let signed_in = if rec.auth_method.uses_browser() {
                        prof.token_path.is_file()
                    } else {
                        rec.id == active_id && active_auth.config_issue().is_none()
                    };
                    if rec.id == active_id || signed_in {
                        Some((rec.id.clone(), rec.auth_method, signed_in))
                    } else {
                        None
                    }
                })
                .collect()
        };

        let mut active_report = None;
        for (id, method, was_signed_in) in targets {
            let prof = AntigravityProfile::for_instance(&self.config.state_dir, &id);
            let report = probe_usage(&runtime, &prof, method, &self.config.extra_env).await;
            if !self.record_profile_usage_checked(&id, method, was_signed_in, &report) {
                continue;
            }
            self.shared.emit(AcpManagerEvent::UsageUpdated {
                profile_id: id.clone(),
                report: report.clone(),
            });
            if id == active_id && self.active_profile_id() == id {
                active_report = Some(report);
            }
        }

        if let Some(report) = active_report {
            *self.latest_usage.write().await = Some(report.clone());
            Ok(report)
        } else {
            self.refresh_usage().await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::profile::AntigravityAuthMethod;
    use super::super::super::usage::{AntigravityUsageWindow, UsageWindowKind};
    use super::super::types::AntigravityAcpConfig;
    use super::*;

    #[tokio::test]
    async fn usage_cache_and_auth_method_persist_across_restarts() {
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let mgr =
                AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
            mgr.add_profile(
                "biz",
                Some("Enterprise"),
                Some(AntigravityAuthMethod::OAuthBusiness),
            )
            .expect("add biz");
            mgr.select_profile("biz").await.expect("select biz");
            mgr.record_profile_usage(
                "biz",
                &AntigravityUsageReport {
                    available: true,
                    checked_at: "2026-12-15T01:00:00Z".to_owned(),
                    reason: None,
                    message: None,
                    windows: vec![AntigravityUsageWindow {
                        id: "session".to_owned(),
                        kind: UsageWindowKind::Session,
                        label: "5h Session".to_owned(),
                        used_percent: 25.0,
                        resets_at: None,
                        window_duration_mins: Some(300),
                    }],
                },
            );
        }

        let rebooted =
            AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
        let status = rebooted.status().await;
        assert_eq!(status.active_profile_id, "biz");
        assert_eq!(status.auth_method, AntigravityAuthMethod::OAuthBusiness);
        let usage = status.usage.expect("restored latest usage");
        assert_eq!(usage.windows.len(), 1);
        assert!((usage.windows[0].used_percent - 25.0).abs() < 1e-6);
    }
}

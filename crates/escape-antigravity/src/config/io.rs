//! JSONC config merging, filesystem discovery, and environment variable overrides.

use super::{AccountSelectionStrategy, AntigravityConfig, SchedulingMode};
use crate::error::{AntigravityError, Result};
use std::path::{Path, PathBuf};

impl AntigravityConfig {
    /// Merge JSONC contents on top of the current configuration.
    pub fn merge_jsonc(&mut self, jsonc_source: &str) -> Result<()> {
        self.merge_jsonc_scoped(jsonc_source, false)
    }

    fn merge_jsonc_scoped(&mut self, jsonc_source: &str, project_scope: bool) -> Result<()> {
        let parsed = jsonc_parser::parse_to_serde_value(
            jsonc_source,
            &jsonc_parser::ParseOptions::default(),
        )
        .map_err(|err| AntigravityError::Config(format!("failed to parse JSONC: {err}")))?;
        let Some(mut override_val) = parsed else {
            return Ok(());
        };
        if project_scope {
            strip_restricted_project_keys(&mut override_val);
        }
        let mut base = serde_json::to_value(&*self)?;
        deep_merge(&mut base, &override_val);
        *self = serde_json::from_value(base).map_err(|err| {
            AntigravityError::Config(format!("invalid antigravity config: {err}"))
        })?;
        self.clamp();
        Ok(())
    }

    /// Apply `ESCAPE_ANTIGRAVITY_*` environment variable overrides.
    pub fn apply_env_overrides(&mut self) {
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_KEEP_THINKING") {
            self.keep_thinking = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_SESSION_RECOVERY") {
            self.session_recovery = v;
        }
        if let Ok(v) = std::env::var("ESCAPE_ANTIGRAVITY_ACCOUNT_SELECTION_STRATEGY") {
            match v.trim().to_ascii_lowercase().as_str() {
                "sticky" => self.account_selection_strategy = AccountSelectionStrategy::Sticky,
                "round-robin" | "round_robin" => {
                    self.account_selection_strategy = AccountSelectionStrategy::RoundRobin;
                }
                "hybrid" => self.account_selection_strategy = AccountSelectionStrategy::Hybrid,
                _ => {}
            }
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_PID_OFFSET_ENABLED") {
            self.pid_offset_enabled = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_SWITCH_ON_FIRST_RATE_LIMIT") {
            self.switch_on_first_rate_limit = v;
        }
        if let Ok(v) = std::env::var("ESCAPE_ANTIGRAVITY_SCHEDULING_MODE") {
            match v.trim().to_ascii_lowercase().as_str() {
                "cache-first" | "cache_first" => {
                    self.scheduling_mode = SchedulingMode::CacheFirst;
                }
                "balance" => self.scheduling_mode = SchedulingMode::Balance,
                "performance-first" | "performance_first" => {
                    self.scheduling_mode = SchedulingMode::PerformanceFirst;
                }
                _ => {}
            }
        }
        if let Some(v) = env_u8("ESCAPE_ANTIGRAVITY_SOFT_QUOTA_THRESHOLD_PERCENT") {
            self.soft_quota_threshold_percent = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_QUOTA_FALLBACK") {
            self.quota_fallback = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_CLI_FIRST") {
            self.cli_first = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_OAUTH_SERVER_BIND_ALL") {
            self.oauth_server_bind_all = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_CLAUDE_TOOL_HARDENING") {
            self.claude_tool_hardening = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_TOOL_ID_RECOVERY") {
            self.tool_id_recovery = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_AUTO_UPDATE") {
            self.auto_update = v;
        }
        if let Some(v) = env_u64("ESCAPE_ANTIGRAVITY_EMPTY_RESPONSE_RETRY_DELAY_MS") {
            self.empty_response_retry_delay_ms = v;
        }
        if let Some(v) = env_u64("ESCAPE_ANTIGRAVITY_EMPTY_RESPONSE_MAX_DELAY_MS") {
            self.empty_response_max_delay_ms = v;
        }
        if let Some(v) = env_bool("ESCAPE_ANTIGRAVITY_DISABLE_SYNTHETIC_THOUGHT_SIGNATURE") {
            self.disable_synthetic_thought_signature = v;
        }
        self.clamp();
    }
}

/// Resolve the base `escape-agent` configuration directory used for Antigravity state files.
///
/// Resolution order (Windows-compatible, Linux behavior unchanged):
/// `ESCAPE_CONFIG_DIR` → `ESCAPE_ANTIGRAVITY_CONFIG_DIR` (legacy crate override) →
/// `XDG_CONFIG_HOME/escape-agent` → (Windows only) `APPDATA/escape-agent` →
/// `HOME/.config/escape-agent` → `USERPROFILE/.config/escape-agent` → `.escape-agent`.
#[must_use]
pub fn resolve_config_dir() -> PathBuf {
    resolve_config_dir_with(|key| std::env::var(key).ok(), cfg!(windows))
}

pub(super) fn resolve_config_dir_with<F>(mut env: F, windows: bool) -> PathBuf
where
    F: FnMut(&str) -> Option<String>,
{
    fn non_empty<F: FnMut(&str) -> Option<String>>(env: &mut F, key: &str) -> Option<String> {
        env(key)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
    for key in ["ESCAPE_CONFIG_DIR", "ESCAPE_ANTIGRAVITY_CONFIG_DIR"] {
        if let Some(dir) = non_empty(&mut env, key) {
            return PathBuf::from(dir);
        }
    }
    if let Some(xdg) = non_empty(&mut env, "XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("escape-agent");
    }
    if windows && let Some(appdata) = non_empty(&mut env, "APPDATA") {
        return PathBuf::from(appdata).join("escape-agent");
    }
    if let Some(home) = non_empty(&mut env, "HOME") {
        return PathBuf::from(home).join(".config").join("escape-agent");
    }
    if let Some(profile) = non_empty(&mut env, "USERPROFILE") {
        return PathBuf::from(profile).join(".config").join("escape-agent");
    }
    PathBuf::from(".escape-agent")
}

/// Discover and load `antigravity.jsonc` / `antigravity.json` (user config -> project config -> env).
pub fn load_config(
    project_dir: Option<&Path>,
    config_dir: Option<&Path>,
) -> Result<AntigravityConfig> {
    let mut cfg = AntigravityConfig::default();

    let user_dir = config_dir.map_or_else(resolve_config_dir, PathBuf::from);
    for candidate in [
        user_dir.join("antigravity.json"),
        user_dir.join("antigravity.jsonc"),
    ] {
        if candidate.is_file() {
            let text = std::fs::read_to_string(&candidate)?;
            cfg.merge_jsonc(&text)?;
        }
    }

    if let Some(proj) = project_dir {
        for candidate in [
            proj.join(".escape-agent").join("antigravity.json"),
            proj.join(".escape-agent").join("antigravity.jsonc"),
        ] {
            if candidate.is_file() {
                let text = std::fs::read_to_string(&candidate)?;
                cfg.merge_jsonc_scoped(&text, true)?;
            }
        }
    }

    cfg.apply_env_overrides();
    Ok(cfg)
}

fn strip_restricted_project_keys(val: &mut serde_json::Value) {
    const RESTRICTED: &[&str] = &[
        "oauth_server_bind_all",
        "auto_update",
        "proactive_token_refresh",
        "proactive_refresh_buffer_seconds",
        "proactive_refresh_interval_seconds",
        "quota_refresh_interval_minutes",
    ];
    if let Some(map) = val.as_object_mut() {
        for key in RESTRICTED {
            map.remove(*key);
        }
    }
}

fn deep_merge(target: &mut serde_json::Value, overlay: &serde_json::Value) {
    match (target, overlay) {
        (serde_json::Value::Object(t_map), serde_json::Value::Object(o_map)) => {
            for (k, v) in o_map {
                match t_map.get_mut(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        t_map.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (t_val, o_val) => *t_val = o_val.clone(),
    }
}

fn env_bool(key: &str) -> Option<bool> {
    let val = std::env::var(key).ok()?;
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn env_u8(key: &str) -> Option<u8> {
    std::env::var(key).ok()?.trim().parse::<u8>().ok()
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

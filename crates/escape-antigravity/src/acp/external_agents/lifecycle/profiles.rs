//! Isolated profile storage for non-Antigravity external CLI agents.
//!
//! Each profile gets a private subdirectory under
//! `<managed_root>/profiles/<agent_id>/<profile_id>/`. Vendor credential files
//! in the user's real home directory (`~/.claude`, `~/.codex`, etc.) are never
//! read, copied, or modified.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use escape_types::ExternalAgentProfileSummary;
use serde::{Deserialize, Serialize};

use crate::acp::error::{AcpError, Result};

const PROFILES_FILE: &str = "profiles.json";
const DEFAULT_PROFILE_ID: &str = "default";
const DEFAULT_PROFILE_LABEL: &str = "Default";
const MAX_PROFILE_ID_LEN: usize = 40;
const MAX_PROFILE_LABEL_LEN: usize = 64;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct ProfileStore {
    #[serde(default)]
    pub(super) active_profile_id: Option<String>,
    #[serde(default)]
    pub(super) profiles: Vec<ExternalAgentProfileSummary>,
}

pub(super) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(super) fn validate_safe_id(raw: &str, kind: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(AcpError::InvalidParams(format!(
            "invalid {kind} identifier '{trimmed}'"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn slugify_profile_id(label: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= MAX_PROFILE_ID_LEN {
            break;
        }
    }
    let cleaned = slug.trim_matches('-').to_owned();
    if cleaned.is_empty() {
        "profile".to_owned()
    } else {
        cleaned
    }
}

pub(super) fn agent_profiles_root(managed_root: &Path, agent_id: &str) -> PathBuf {
    managed_root.join("profiles").join(agent_id)
}

pub(super) fn profile_home_dir(managed_root: &Path, agent_id: &str, profile_id: &str) -> PathBuf {
    agent_profiles_root(managed_root, agent_id).join(profile_id)
}

pub(super) fn load_store(managed_root: &Path, agent_id: &str) -> ProfileStore {
    let path = agent_profiles_root(managed_root, agent_id).join(PROFILES_FILE);
    let Ok(bytes) = fs::read(path) else {
        return ProfileStore::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub(super) fn save_store(managed_root: &Path, agent_id: &str, store: &ProfileStore) -> Result<()> {
    let dir = agent_profiles_root(managed_root, agent_id);
    ensure_private_dir(&dir)?;
    let bytes = serde_json::to_vec_pretty(store)?;
    crate::storage::write_private_atomic(&dir.join(PROFILES_FILE), &bytes)?;
    Ok(())
}

pub(super) fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub(super) fn ensure_default_profile(
    managed_root: &Path,
    agent_id: &str,
) -> Result<ExternalAgentProfileSummary> {
    validate_safe_id(agent_id, "agent")?;
    let mut store = load_store(managed_root, agent_id);
    if let Some(id) = store
        .active_profile_id
        .clone()
        .filter(|id| store.profiles.iter().any(|p| &p.id == id))
        && let Some(profile) = store.profiles.iter().find(|p| p.id == id)
    {
        let mut out = profile.clone();
        out.active = true;
        return Ok(out);
    }
    if let Some(first) = store.profiles.first() {
        let id = first.id.clone();
        store.active_profile_id = Some(id);
        save_store(managed_root, agent_id, &store)?;
        let mut out = first.clone();
        out.active = true;
        return Ok(out);
    }
    add_profile_inner(
        managed_root,
        agent_id,
        DEFAULT_PROFILE_LABEL,
        Some(DEFAULT_PROFILE_ID),
    )
}

pub(super) fn add_profile(
    managed_root: &Path,
    agent_id: &str,
    label: &str,
) -> Result<ExternalAgentProfileSummary> {
    validate_safe_id(agent_id, "agent")?;
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err(AcpError::InvalidParams(
            "profile label must not be empty".to_owned(),
        ));
    }
    if trimmed.len() > MAX_PROFILE_LABEL_LEN {
        return Err(AcpError::InvalidParams(format!(
            "profile label must be at most {MAX_PROFILE_LABEL_LEN} bytes"
        )));
    }
    add_profile_inner(managed_root, agent_id, trimmed, None)
}

fn add_profile_inner(
    managed_root: &Path,
    agent_id: &str,
    label: &str,
    preferred_id: Option<&str>,
) -> Result<ExternalAgentProfileSummary> {
    let mut store = load_store(managed_root, agent_id);
    let base = preferred_id.map_or_else(|| slugify_profile_id(label), str::to_owned);
    let mut candidate = base.clone();
    let mut suffix = 2_u32;
    while store.profiles.iter().any(|p| p.id == candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    let home = profile_home_dir(managed_root, agent_id, &candidate);
    ensure_private_dir(&home)?;
    let entry = ExternalAgentProfileSummary {
        id: candidate.clone(),
        label: label.to_owned(),
        active: true,
        signed_in: false,
        created_at: now_epoch_ms(),
        last_used_at: None,
    };
    for existing in &mut store.profiles {
        existing.active = false;
    }
    store.active_profile_id = Some(candidate);
    store.profiles.push(entry.clone());
    save_store(managed_root, agent_id, &store)?;
    Ok(entry)
}

pub(super) fn select_profile(
    managed_root: &Path,
    agent_id: &str,
    profile_id: &str,
) -> Result<ExternalAgentProfileSummary> {
    validate_safe_id(agent_id, "agent")?;
    validate_safe_id(profile_id, "profile")?;
    let mut store = load_store(managed_root, agent_id);
    let Some(idx) = store.profiles.iter().position(|p| p.id == profile_id) else {
        return Err(AcpError::InvalidParams(format!(
            "profile '{profile_id}' not found for agent '{agent_id}'"
        )));
    };
    for (i, item) in store.profiles.iter_mut().enumerate() {
        item.active = i == idx;
    }
    store.active_profile_id = Some(profile_id.to_owned());
    let selected = store.profiles[idx].clone();
    save_store(managed_root, agent_id, &store)?;
    Ok(selected)
}

pub(super) fn set_profile_signed_in(
    managed_root: &Path,
    agent_id: &str,
    profile_id: &str,
    signed_in: bool,
) -> Result<()> {
    validate_safe_id(agent_id, "agent")?;
    validate_safe_id(profile_id, "profile")?;
    let mut store = load_store(managed_root, agent_id);
    let Some(profile) = store.profiles.iter_mut().find(|p| p.id == profile_id) else {
        return Err(AcpError::InvalidParams(format!(
            "profile '{profile_id}' not found for agent '{agent_id}'"
        )));
    };
    profile.signed_in = signed_in;
    if signed_in {
        profile.last_used_at = Some(now_epoch_ms());
    }
    save_store(managed_root, agent_id, &store)?;
    Ok(())
}

pub(super) fn remove_profile(managed_root: &Path, agent_id: &str, profile_id: &str) -> Result<()> {
    validate_safe_id(agent_id, "agent")?;
    validate_safe_id(profile_id, "profile")?;
    let mut store = load_store(managed_root, agent_id);
    let before = store.profiles.len();
    store.profiles.retain(|p| p.id != profile_id);
    if store.profiles.len() == before {
        return Err(AcpError::InvalidParams(format!(
            "profile '{profile_id}' not found for agent '{agent_id}'"
        )));
    }
    if store.active_profile_id.as_deref() == Some(profile_id) {
        store.active_profile_id = store.profiles.first().map(|p| p.id.clone());
    }
    let dir = profile_home_dir(managed_root, agent_id, profile_id);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    save_store(managed_root, agent_id, &store)?;
    Ok(())
}

pub(super) fn wipe_profile_dir(
    managed_root: &Path,
    agent_id: &str,
    profile_id: &str,
) -> Result<()> {
    validate_safe_id(agent_id, "agent")?;
    validate_safe_id(profile_id, "profile")?;
    let dir = profile_home_dir(managed_root, agent_id, profile_id);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    ensure_private_dir(&dir)?;
    Ok(())
}

/// Builds clean isolated environment variables confining a vendor CLI to `profile_dir`.
pub(super) fn isolated_env(profile_dir: &Path) -> Result<Vec<(String, String)>> {
    let config_dir = profile_dir.join(".config");
    let data_dir = profile_dir.join(".local/share");
    let state_dir = profile_dir.join(".local/state");
    let cache_dir = profile_dir.join(".cache");
    let codex_dir = profile_dir.join(".codex");
    let claude_dir = profile_dir.join(".claude");
    let gemini_dir = profile_dir.join(".gemini");
    for sub in [
        profile_dir,
        &config_dir,
        &data_dir,
        &state_dir,
        &cache_dir,
        &codex_dir,
        &claude_dir,
        &gemini_dir,
    ] {
        ensure_private_dir(sub)?;
    }
    let home = profile_dir.to_string_lossy().into_owned();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut env = vec![
        ("HOME".to_owned(), home.clone()),
        (
            "XDG_CONFIG_HOME".to_owned(),
            config_dir.to_string_lossy().into_owned(),
        ),
        (
            "XDG_DATA_HOME".to_owned(),
            data_dir.to_string_lossy().into_owned(),
        ),
        (
            "XDG_STATE_HOME".to_owned(),
            state_dir.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CACHE_HOME".to_owned(),
            cache_dir.to_string_lossy().into_owned(),
        ),
        (
            "CODEX_HOME".to_owned(),
            codex_dir.to_string_lossy().into_owned(),
        ),
        (
            "CLAUDE_CONFIG_DIR".to_owned(),
            claude_dir.to_string_lossy().into_owned(),
        ),
        (
            "GEMINI_CLI_HOME".to_owned(),
            gemini_dir.to_string_lossy().into_owned(),
        ),
    ];
    #[cfg(windows)]
    {
        env.push(("USERPROFILE".to_owned(), home));
        env.push((
            "APPDATA".to_owned(),
            config_dir.to_string_lossy().into_owned(),
        ));
        env.push((
            "LOCALAPPDATA".to_owned(),
            data_dir.to_string_lossy().into_owned(),
        ));
    }
    Ok(env)
}

//! Isolated Antigravity ACP profile setup, `~/.gemini` config linking, OAuth URL /
//! loopback validation, headless `--login` flow, and profile MCP settle detection.
//!
//! Mirrors T3 Code's hardened isolation boundary:
//! - Private `--gemini-dir` & `--app-data-dir antigravity-acp` with `0o700` dirs
//! - `AGY_ACP_FORCE_FILE_STORAGE=1` + `SSH_CONNECTION` loopback so `agy` stores
//!   credentials per profile instead of sharing a single OS keyring slot
//! - Secret-free `settings.json` (API keys only enter runtime child env when needed)
//! - Strict Google OAuth & loopback callback validation + symlink-proof path checks

mod mcp_links;
mod oauth;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::discovery::{managed_child_env, resolve_ca_bundle};
use super::error::Result;
use mcp_links::link_user_gemini_config;

pub use mcp_links::{
    filter_duplicate_mcp_servers, parse_language_server_port, read_profile_mcp_names,
    wait_for_profile_mcp_servers,
};
pub use oauth::{
    CodeLoginProcess, LoginRedirectKind, PendingOAuthAuthorization, forward_loopback_callback,
    friendly_auth_error, is_sign_in_required_rpc, parse_authorization_url, validate_callback_url,
    validate_login_code_response,
};

/// Authentication mode selected for an Antigravity ACP profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AntigravityAuthMethod {
    #[default]
    #[serde(rename = "oauth-personal")]
    OAuthPersonal,
    #[serde(rename = "oauth-business")]
    OAuthBusiness,
    GeminiApiKey,
    AgentPlatform,
}

impl AntigravityAuthMethod {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OAuthPersonal => "oauth-personal",
            Self::OAuthBusiness => "oauth-business",
            Self::GeminiApiKey => "gemini-api-key",
            Self::AgentPlatform => "agent-platform",
        }
    }

    #[must_use]
    pub const fn uses_browser(self) -> bool {
        matches!(self, Self::OAuthPersonal | Self::OAuthBusiness)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::OAuthPersonal => "Google account",
            Self::OAuthBusiness => "Gemini Enterprise",
            Self::GeminiApiKey => "Gemini API key",
            Self::AgentPlatform => "Agent Platform / Vertex AI",
        }
    }
}

/// Auth configuration passed to an isolated ACP profile (`api_key` stays in memory).
#[derive(Clone, Default)]
pub struct AntigravityAuthConfig {
    pub auth_method: AntigravityAuthMethod,
    pub api_key: Zeroizing<String>,
    pub gcp_project: String,
    pub gcp_location: String,
}

impl std::fmt::Debug for AntigravityAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AntigravityAuthConfig")
            .field("auth_method", &self.auth_method)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field("gcp_project", &self.gcp_project)
            .field("gcp_location", &self.gcp_location)
            .finish()
    }
}

impl AntigravityAuthConfig {
    /// Updates the in-memory secret API key safely using `Zeroizing`.
    #[must_use]
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Zeroizing::new(key.into());
        self
    }

    /// Returns a human-readable validation error if required settings are missing.
    #[must_use]
    pub fn config_issue(&self) -> Option<String> {
        match self.auth_method {
            AntigravityAuthMethod::OAuthPersonal => None,
            AntigravityAuthMethod::OAuthBusiness => {
                if !self.gcp_project.trim().is_empty() && !self.gcp_location.trim().is_empty() {
                    None
                } else {
                    Some(
                        "Gemini Enterprise needs a GCP project and location in Antigravity ACP settings."
                            .to_owned(),
                    )
                }
            }
            AntigravityAuthMethod::GeminiApiKey => {
                if self.api_key.trim().is_empty() {
                    Some("Enter a Gemini API key in Antigravity ACP settings.".to_owned())
                } else {
                    None
                }
            }
            AntigravityAuthMethod::AgentPlatform => {
                if !self.api_key.trim().is_empty()
                    || (!self.gcp_project.trim().is_empty() && !self.gcp_location.trim().is_empty())
                {
                    None
                } else {
                    Some(
                        "Agent Platform needs an API key, or a GCP project and location."
                            .to_owned(),
                    )
                }
            }
        }
    }

    fn settings_json(&self) -> String {
        let mut root = json!({
            "auth": { "type": self.auth_method.as_str() }
        });
        let mut gcp = serde_json::Map::new();
        if !self.gcp_project.trim().is_empty() {
            gcp.insert("project".to_owned(), json!(self.gcp_project.trim()));
        }
        if !self.gcp_location.trim().is_empty() {
            gcp.insert("location".to_owned(), json!(self.gcp_location.trim()));
        }
        if !gcp.is_empty()
            && let Some(obj) = root.as_object_mut()
        {
            obj.insert("gcp".to_owned(), Value::Object(gcp));
        }
        let mut out = serde_json::to_string(&root).unwrap_or_else(|_| "{}".to_owned());
        out.push('\n');
        out
    }
}

/// Verified regular file/directory under the canonical profile root (no symlink along any segment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPath {
    pub path: PathBuf,
    pub dev_ino: Option<(u64, u64)>,
    pub size: u64,
}

/// Proves that `segments` resolve directly beneath canonical `profile_root` with
/// zero symlinks in any path component. Prevents symlink-based hijacking across
/// Antigravity conversation DBs or transcripts.
#[must_use]
pub fn antigravity_managed_path(
    profile_root: &Path,
    segments: &[&str],
    expect_file: bool,
) -> Option<ManagedPath> {
    let canonical_root = std::fs::canonicalize(profile_root).ok()?;
    let mut current = canonical_root;
    let mut last_meta = None;
    for (idx, segment) in segments.iter().enumerate() {
        current = current.join(segment);
        let meta = std::fs::symlink_metadata(&current).ok()?;
        let is_last_file = expect_file && idx + 1 == segments.len();
        if meta.file_type().is_symlink() {
            return None;
        }
        if is_last_file {
            if !meta.is_file() {
                return None;
            }
        } else if !meta.is_dir() {
            return None;
        }
        last_meta = Some(meta);
    }
    let meta = last_meta?;
    let real = std::fs::canonicalize(&current).ok()?;
    if real != current {
        return None;
    }
    #[cfg(unix)]
    let dev_ino = {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let dev_ino = None;
    Some(ManagedPath {
        path: real,
        dev_ino,
        size: meta.len(),
    })
}

/// Validates that `session_id` contains only safe path-component characters.
#[must_use]
pub(in crate::acp) fn is_valid_acp_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Verifies that no symlink exists along any present segment of
/// `<profile_dir>/antigravity-acp/conversations/<session_id>.db`.
#[must_use]
pub(in crate::acp) fn has_safe_acp_session_storage(profile_dir: &Path, session_id: &str) -> bool {
    if !is_valid_acp_session_id(session_id) {
        return false;
    }
    let Ok(canonical_root) = std::fs::canonicalize(profile_dir) else {
        // Test profiles without a materialized directory yet still pass character validation.
        return true;
    };
    let filename = format!("{session_id}.db");
    let segments = ["antigravity-acp", "conversations", &filename];
    let mut current = canonical_root;
    for (idx, segment) in segments.iter().enumerate() {
        current = current.join(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return false;
                }
                let is_last_file = idx + 1 == segments.len();
                if is_last_file {
                    if !meta.is_file() {
                        return false;
                    }
                    if std::fs::canonicalize(&current).ok().as_ref() != Some(&current) {
                        return false;
                    }
                } else if !meta.is_dir() {
                    return false;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => return false,
        }
    }
    true
}

/// Isolated Antigravity ACP profile on disk.
#[derive(Debug, Clone)]
pub struct AntigravityProfile {
    pub gemini_home: PathBuf,
    pub acp_dir: PathBuf,
    pub token_path: PathBuf,
    pub usage_home: PathBuf,
    pub ca_bundle_path: Option<PathBuf>,
}

impl AntigravityProfile {
    /// Derives isolated profile paths for `profile_id` under `state_dir`.
    #[must_use]
    pub fn for_instance(state_dir: &Path, profile_id: &str) -> Self {
        let digest = Sha256::digest(profile_id.as_bytes());
        let key = hex::encode(digest);
        let gemini_home = state_dir.join("providers").join("antigravity").join(&key);
        let acp_dir = gemini_home.join("antigravity-acp");
        let token_path = acp_dir.join("antigravity-oauth-token");
        let usage_home = gemini_home.join("usage-home");
        let ca_bundle_path = resolve_ca_bundle(std::env::var("NIX_SSL_CERT_FILE").ok().as_deref());
        Self {
            gemini_home,
            acp_dir,
            token_path,
            usage_home,
            ca_bundle_path,
        }
    }

    /// Prepares directories, secret-free `settings.json`, and links `~/.gemini` rules/skills/MCPs.
    pub fn prepare(&self, auth: &AntigravityAuthConfig, user_home: Option<&Path>) -> Result<()> {
        for dir in [&self.gemini_home, &self.acp_dir] {
            std::fs::create_dir_all(dir)?;
            set_private_dir_perms(dir)?;
        }
        let settings_path = self.acp_dir.join("settings.json");
        std::fs::write(&settings_path, auth.settings_json())?;
        set_private_file_perms(&settings_path)?;

        let home = user_home.map(PathBuf::from).or_else(default_user_home);
        if let Some(home) = home {
            link_user_gemini_config(&self.gemini_home, &home);
        }
        Ok(())
    }

    /// Arguments passed to `agy` to run ACP against this isolated profile.
    #[must_use]
    pub fn acp_args(&self, log_file: Option<&Path>) -> Vec<String> {
        let mut args = vec![
            "acp".to_owned(),
            "--gemini-dir".to_owned(),
            self.gemini_home.display().to_string(),
            "--app-data-dir".to_owned(),
            "antigravity-acp".to_owned(),
        ];
        if let Some(log) = log_file {
            args.push("--log-file".to_owned());
            args.push(log.display().to_string());
        }
        args
    }

    /// Builds `extra_env` for spawning `agy` inside this isolated profile.
    #[must_use]
    pub fn child_env(
        &self,
        auth: &AntigravityAuthConfig,
        suppress_browser: bool,
    ) -> Vec<(String, String)> {
        let mut vars = managed_child_env(std::env::var("NO_PROXY").ok().as_deref());
        vars.push((
            "GEMINI_HOME".to_owned(),
            self.gemini_home.display().to_string(),
        ));
        vars.push(("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned()));
        vars.push(("PYTHONUNBUFFERED".to_owned(), "1".to_owned()));
        vars.push(("ELECTRON_RUN_AS_NODE".to_owned(), "1".to_owned()));
        if auth.auth_method == AntigravityAuthMethod::OAuthPersonal {
            let ssh = std::env::var("SSH_CONNECTION")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
            vars.push(("SSH_CONNECTION".to_owned(), ssh));
        }
        if auth.auth_method == AntigravityAuthMethod::GeminiApiKey && !auth.api_key.is_empty() {
            vars.push(("GEMINI_API_KEY".to_owned(), auth.api_key.to_string()));
        } else if auth.auth_method == AntigravityAuthMethod::AgentPlatform
            && !auth.api_key.is_empty()
        {
            vars.push(("GOOGLE_API_KEY".to_owned(), auth.api_key.to_string()));
        }
        if let Some(ca) = &self.ca_bundle_path {
            vars.push(("SSL_CERT_FILE".to_owned(), ca.display().to_string()));
        }
        if suppress_browser {
            #[cfg(unix)]
            vars.push(("BROWSER".to_owned(), "/bin/true".to_owned()));
        }
        vars
    }

    /// Environment for running `agy usage --json` against a temporary HOME copy of the token.
    #[must_use]
    pub fn usage_env(&self) -> Vec<(String, String)> {
        let mut vars = managed_child_env(std::env::var("NO_PROXY").ok().as_deref());
        let home_str = self.usage_home.display().to_string();
        vars.push(("HOME".to_owned(), home_str.clone()));
        vars.push(("USERPROFILE".to_owned(), home_str));
        vars.push(("AGY_ACP_FORCE_FILE_STORAGE".to_owned(), "1".to_owned()));
        let ssh = std::env::var("SSH_CONNECTION")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_owned());
        vars.push(("SSH_CONNECTION".to_owned(), ssh));
        if let Some(ca) = &self.ca_bundle_path {
            vars.push(("SSL_CERT_FILE".to_owned(), ca.display().to_string()));
        }
        for key in [
            "PATH",
            "SYSTEMROOT",
            "TMPDIR",
            "TEMP",
            "TMP",
            "XDG_RUNTIME_DIR",
        ] {
            if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
                vars.push((key.to_owned(), val.to_string_lossy().into_owned()));
            }
        }
        vars
    }

    /// Copies the profile token to `usage_home/.gemini/antigravity-cli/antigravity-oauth-token`
    /// so `agy usage --json` reads the current instance sign-in without touching user `$HOME`.
    pub fn sync_usage_token(&self) -> Result<bool> {
        let usage_token = self
            .usage_home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        if !self.token_path.is_file() {
            let _ = std::fs::remove_file(&usage_token);
            return Ok(false);
        }
        if let Some(parent) = usage_token.parent() {
            std::fs::create_dir_all(parent)?;
            set_private_dir_perms(parent)?;
        }
        std::fs::copy(&self.token_path, &usage_token)?;
        set_private_file_perms(&usage_token)?;
        Ok(true)
    }

    /// Removes the copied usage token (call on sign-out).
    pub fn clear_usage_token(&self) {
        let usage_token = self
            .usage_home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        let _ = std::fs::remove_file(usage_token);
    }

    /// Appends `_meta.antigravity.systemPrompt.append` when supported by `capabilities`.
    #[must_use]
    pub fn session_meta(
        append_system_prompt: Option<&str>,
        supports_append: bool,
    ) -> Option<Value> {
        let text = append_system_prompt?.trim();
        if !supports_append || text.is_empty() {
            return None;
        }
        Some(json!({
            "antigravity": {
                "systemPrompt": { "append": text }
            }
        }))
    }
}

fn default_user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn set_private_dir_perms(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
fn set_private_file_perms(file: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

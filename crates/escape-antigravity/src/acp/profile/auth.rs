//! ACP auth config types and symlink-proof profile storage path validation.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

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

    pub(super) fn settings_json(&self) -> String {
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

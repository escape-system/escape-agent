//! MCP server configuration, matching the upstream `Mcp` schema keys.
//!
//! Timeouts are milliseconds, exactly as the upstream schema documents them.
//! [`McpConfig::from_value`] accepts the merged `mcp` config document and
//! returns typed errors instead of panicking on malformed entries.

mod parse;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{McpError, McpResult};

pub use parse::{McpConfig, McpServerConfig, expand_placeholders};

/// Default startup timeout.
pub const DEFAULT_STARTUP_MS: u64 = 30_000;
/// Default catalog (list) timeout.
pub const DEFAULT_CATALOG_MS: u64 = 30_000;
/// Default execution timeout: 12 hours.
pub const DEFAULT_EXECUTION_MS: u64 = 12 * 60 * 60 * 1_000;
/// Protocol revision spoken by the default (`legacy`) handshake.
pub const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";
/// Newest revision this client understands as a pinned protocol.
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";

/// `mcp.timeout` in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<u64>,
}

impl TimeoutConfig {
    /// Startup timeout with defaults applied.
    #[must_use]
    pub fn startup(&self) -> Duration {
        Duration::from_millis(self.startup.unwrap_or(DEFAULT_STARTUP_MS))
    }

    /// Catalog timeout with defaults applied.
    #[must_use]
    pub fn catalog(&self) -> Duration {
        Duration::from_millis(self.catalog.unwrap_or(DEFAULT_CATALOG_MS))
    }

    /// Execution timeout with defaults applied.
    #[must_use]
    pub fn execution(&self) -> Duration {
        Duration::from_millis(self.execution.unwrap_or(DEFAULT_EXECUTION_MS))
    }

    /// Overlays `other` on `self`, preferring the values in `other`.
    #[must_use]
    pub fn merged_with(&self, other: &Self) -> Self {
        Self {
            startup: other.startup.or(self.startup),
            catalog: other.catalog.or(self.catalog),
            execution: other.execution.or(self.execution),
        }
    }

    pub(super) fn validate(&self, path: &str) -> McpResult<()> {
        for (key, value) in [
            ("startup", self.startup),
            ("catalog", self.catalog),
            ("execution", self.execution),
        ] {
            if value == Some(0) {
                return Err(McpError::Config(format!(
                    "{path}.{key} must be a positive number of milliseconds"
                )));
            }
        }
        Ok(())
    }
}

/// MCP protocol negotiation mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    /// Initialize handshake with revisions up to `2025-11-25`.
    #[default]
    #[serde(rename = "legacy")]
    Legacy,
    /// Probe `2026-07-28`, fall back to the legacy handshake.
    #[serde(rename = "auto")]
    Auto,
    /// Require revision `2026-07-28`.
    #[serde(rename = "2026-07-28")]
    V2026_07_28,
}

impl Protocol {
    /// Version sent by the first initialize attempt.
    #[must_use]
    pub fn initial_version(self) -> &'static str {
        match self {
            Self::Legacy => LEGACY_PROTOCOL_VERSION,
            Self::Auto | Self::V2026_07_28 => MODERN_PROTOCOL_VERSION,
        }
    }

    /// Whether a failed modern probe may fall back to the legacy handshake.
    #[must_use]
    pub fn allows_legacy_fallback(self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// OAuth options for a remote server (`oauth: { ... }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_server_metadata_url: Option<String>,
}

impl OAuthConfig {
    fn validate(&self, path: &str) -> McpResult<()> {
        if let Some(port) = self.callback_port
            && port == 0
        {
            return Err(McpError::Config(format!(
                "{path}.callback_port must be between 1 and 65535"
            )));
        }
        Ok(())
    }
}

/// `oauth` is either an object or the literal `false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OAuthSetting {
    Enabled(OAuthConfig),
    Disabled(bool),
}

impl OAuthSetting {
    /// Returns the configuration, or `None` when OAuth is disabled.
    #[must_use]
    pub fn enabled(&self) -> Option<&OAuthConfig> {
        match self {
            Self::Enabled(config) => Some(config),
            Self::Disabled(_) => None,
        }
    }

    fn validate(&self, path: &str) -> McpResult<()> {
        match self {
            Self::Enabled(config) => config.validate(path),
            Self::Disabled(false) => Ok(()),
            Self::Disabled(true) => Err(McpError::Config(format!(
                "{path} must be an object or false"
            ))),
        }
    }
}

/// A stdio MCP server (`type: "local"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalConfig {
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environment: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
}

impl LocalConfig {
    pub(super) fn validate(&self, path: &str) -> McpResult<()> {
        if self.command.is_empty() || self.command[0].trim().is_empty() {
            return Err(McpError::Config(format!(
                "{path}.command must contain at least one element"
            )));
        }
        if let Some(timeout) = &self.timeout {
            timeout.validate(&format!("{path}.timeout"))?;
        }
        Ok(())
    }
}

/// A remote MCP server (`type: "remote"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codemode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
}

impl RemoteConfig {
    pub(super) fn validate(&self, path: &str) -> McpResult<()> {
        let url = url::Url::parse(&self.url)
            .map_err(|error| McpError::Config(format!("{path}.url is invalid: {error}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(McpError::Config(format!(
                "{path}.url must use http or https"
            )));
        }
        if let Some(timeout) = &self.timeout {
            timeout.validate(&format!("{path}.timeout"))?;
        }
        if let Some(oauth) = &self.oauth {
            oauth.validate(&format!("{path}.oauth"))?;
        }
        Ok(())
    }
}

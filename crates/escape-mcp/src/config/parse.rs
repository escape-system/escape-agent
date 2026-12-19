//! MCP server configuration parsing, validation, and placeholder expansion.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{McpError, McpResult};

use super::{LocalConfig, Protocol, RemoteConfig, TimeoutConfig};

/// A configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpServerConfig {
    Local(LocalConfig),
    Remote(RemoteConfig),
}

impl McpServerConfig {
    /// Validates and converts one server entry.
    pub fn from_value(path: &str, value: &Value) -> McpResult<Self> {
        let config: Self = serde_json::from_value(value.clone())
            .map_err(|error| McpError::Config(format!("{path}: {error}")))?;
        config.validate(path)?;
        Ok(config)
    }

    /// Parses the `mcp.servers` object.
    pub fn parse_servers(value: &Value) -> McpResult<BTreeMap<String, Self>> {
        let Some(object) = value.as_object() else {
            return Err(McpError::Config("mcp.servers must be an object".to_owned()));
        };
        let mut servers = BTreeMap::new();
        for (name, entry) in object {
            let path = format!("mcp.servers.{name}");
            servers.insert(name.clone(), Self::from_value(&path, entry)?);
        }
        Ok(servers)
    }

    /// Validates this entry.
    pub fn validate(&self, path: &str) -> McpResult<()> {
        match self {
            Self::Local(config) => config.validate(path),
            Self::Remote(config) => config.validate(path),
        }
    }

    /// Whether the server is disabled by configuration.
    #[must_use]
    pub fn disabled(&self) -> bool {
        match self {
            Self::Local(config) => config.disabled.unwrap_or(false),
            Self::Remote(config) => config.disabled.unwrap_or(false),
        }
    }

    /// Whether tools are exposed through Code Mode (defaults to true upstream).
    #[must_use]
    pub fn codemode(&self) -> bool {
        match self {
            Self::Local(config) => config.codemode.unwrap_or(true),
            Self::Remote(config) => config.codemode.unwrap_or(true),
        }
    }

    /// Server-local timeout overrides.
    #[must_use]
    pub fn timeout(&self) -> TimeoutConfig {
        match self {
            Self::Local(config) => config.timeout.clone().unwrap_or_default(),
            Self::Remote(config) => config.timeout.clone().unwrap_or_default(),
        }
    }

    /// Protocol negotiation mode (defaults to legacy).
    #[must_use]
    pub fn protocol(&self) -> Protocol {
        match self {
            Self::Local(config) => config.protocol.unwrap_or_default(),
            Self::Remote(config) => config.protocol.unwrap_or_default(),
        }
    }
}

/// Parsed `mcp` config document: global timeout plus servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<TimeoutConfig>,
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerConfig>,
}

impl McpConfig {
    /// Parses the merged `mcp` document. Missing sections yield an empty config.
    pub fn from_value(value: &Value) -> McpResult<Self> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let Some(object) = value.as_object() else {
            return Err(McpError::Config("mcp must be an object".to_owned()));
        };
        let timeout = match object.get("timeout") {
            Some(value) => Some(
                serde_json::from_value::<TimeoutConfig>(value.clone())
                    .map_err(|error| McpError::Config(format!("mcp.timeout: {error}")))?,
            ),
            None => None,
        };
        if let Some(timeout) = &timeout {
            timeout.validate("mcp.timeout")?;
        }
        let servers = match object.get("servers") {
            Some(value) => McpServerConfig::parse_servers(value)?,
            None => BTreeMap::new(),
        };
        Ok(Self { timeout, servers })
    }

    /// Effective timeouts for one server: global values under server overrides.
    #[must_use]
    pub fn timeout_for(&self, name: &str) -> TimeoutConfig {
        let mut resolved = self.timeout.clone().unwrap_or_default();
        if let Some(server) = self.servers.get(name) {
            resolved = resolved.merged_with(&server.timeout());
        }
        resolved
    }
}

/// Expands `{env:VAR}` and `{file:path}` placeholders in config string maps.
///
/// Errors are returned for unset environment variables and unreadable files so
/// a typo never silently sends an empty header.
pub fn expand_placeholders<S: std::hash::BuildHasher>(
    map: &BTreeMap<String, String>,
    environment: &HashMap<String, String, S>,
) -> McpResult<BTreeMap<String, String>> {
    let mut expanded = BTreeMap::new();
    for (key, value) in map {
        expanded.insert(key.clone(), expand_value(value, environment)?);
    }
    Ok(expanded)
}

pub(super) fn environment_value<'a, S: std::hash::BuildHasher>(
    environment: &'a HashMap<String, String, S>,
    name: &str,
    case_insensitive: bool,
) -> Option<&'a str> {
    if let Some(value) = environment.get(name) {
        return Some(value.as_str());
    }
    if case_insensitive {
        return environment
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str());
    }
    None
}

fn expand_value<S: std::hash::BuildHasher>(
    value: &str,
    environment: &HashMap<String, String, S>,
) -> McpResult<String> {
    let case_insensitive = cfg!(windows);
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('{') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            output.push_str(&rest[start..]);
            return Ok(output);
        };
        let token = &after[..end];
        if let Some(name) = token.strip_prefix("env:") {
            let Some(found) = environment_value(environment, name, case_insensitive) else {
                return Err(McpError::Config(format!(
                    "environment variable {name} is not set"
                )));
            };
            output.push_str(found);
        } else if let Some(path) = token.strip_prefix("file:") {
            let content = std::fs::read_to_string(path).map_err(|error| {
                McpError::Config(format!(
                    "unable to read {path} for config substitution: {error}"
                ))
            })?;
            output.push_str(content.trim_end_matches(['\r', '\n']));
        } else {
            output.push('{');
            output.push_str(token);
            output.push('}');
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

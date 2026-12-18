//! Typed tool visibility, output, read, and permission-policy configuration.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::permissions::{Effect, ShellSearchPolicy};

/// Search visibility defaults shared across `glob`, `grep`, `code_intel`, and `/api/fs/find`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchToolsConfig {
    /// Include gitignored paths (such as `node_modules/`, `target/`, `dist/`) by default.
    pub include_gitignored: bool,
    /// Include hidden dotfiles and dot-directories (excluding `.git/`) by default.
    pub include_hidden: bool,
    /// Include gitignored directories during `code_intel` indexing (off by default to bound RAM).
    pub code_intel_include_gitignored: bool,
}

impl Default for SearchToolsConfig {
    fn default() -> Self {
        Self {
            include_gitignored: true,
            include_hidden: true,
            code_intel_include_gitignored: false,
        }
    }
}

/// Tool output truncation limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputToolsConfig {
    pub max_lines: usize,
    pub max_bytes: usize,
}

impl Default for OutputToolsConfig {
    fn default() -> Self {
        Self {
            max_lines: 2000,
            max_bytes: 51_200,
        }
    }
}

/// Default read-tool behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReadToolsConfig {
    pub whole_default: bool,
}

/// Consolidated live `tools` configuration extracted from the merged document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ToolsConfig {
    pub search: SearchToolsConfig,
    pub output: OutputToolsConfig,
    pub read: ReadToolsConfig,
    pub shell_search_policy: ShellSearchPolicy,
    pub sandbox: Option<String>,
    pub writable_paths: Vec<String>,
    pub scrub_secrets: bool,
}

impl ToolsConfig {
    /// Parse `tools`, `tool_output`, and `permissions_policy` from a merged config document.
    #[must_use]
    pub fn from_merged(merged: &Value) -> Self {
        let mut cfg = Self::default();
        if let Some(tools) = merged.get("tools").and_then(Value::as_object) {
            if let Some(search) = tools.get("search").and_then(Value::as_object) {
                if let Some(v) = search.get("include_gitignored").and_then(Value::as_bool) {
                    cfg.search.include_gitignored = v;
                }
                if let Some(v) = search.get("include_hidden").and_then(Value::as_bool) {
                    cfg.search.include_hidden = v;
                }
                if let Some(v) = search
                    .get("code_intel_include_gitignored")
                    .and_then(Value::as_bool)
                {
                    cfg.search.code_intel_include_gitignored = v;
                }
            }
            if let Some(output) = tools.get("output").and_then(Value::as_object) {
                if let Some(v) = output.get("max_lines").and_then(Value::as_u64) {
                    cfg.output.max_lines = usize::try_from(v.max(10)).unwrap_or(usize::MAX);
                }
                if let Some(v) = output.get("max_bytes").and_then(Value::as_u64) {
                    cfg.output.max_bytes = usize::try_from(v.max(1024)).unwrap_or(usize::MAX);
                }
            }
            if let Some(read) = tools.get("read").and_then(Value::as_object)
                && let Some(v) = read.get("whole_default").and_then(Value::as_bool)
            {
                cfg.read.whole_default = v;
            }
            if let Some(policy) = tools
                .get("shell_search_policy")
                .and_then(Value::as_str)
                .and_then(ShellSearchPolicy::parse)
            {
                cfg.shell_search_policy = policy;
            }
            if let Some(sandbox) = tools.get("sandbox").and_then(Value::as_str) {
                let trimmed = sandbox.trim();
                if !trimmed.is_empty() {
                    cfg.sandbox = Some(trimmed.to_owned());
                }
            }
            if let Some(paths) = tools.get("writable_paths").and_then(Value::as_array) {
                cfg.writable_paths = paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
            }
            if let Some(scrub) = tools.get("scrub_secrets").and_then(Value::as_bool) {
                cfg.scrub_secrets = scrub;
            }
        }
        // Top-level `tool_output` stays respected when present.
        if let Some(output) = merged.get("tool_output").and_then(Value::as_object) {
            if let Some(v) = output.get("max_lines").and_then(Value::as_u64) {
                cfg.output.max_lines = usize::try_from(v.max(10)).unwrap_or(usize::MAX);
            }
            if let Some(v) = output.get("max_bytes").and_then(Value::as_u64) {
                cfg.output.max_bytes = usize::try_from(v.max(1024)).unwrap_or(usize::MAX);
            }
        }
        // `permissions_policy.shell_search_policy` (normalized from `permissions.shell_search_policy`)
        // wins when explicitly set.
        if let Some(policy) = merged
            .get("permissions_policy")
            .and_then(|p| p.get("shell_search_policy"))
            .and_then(Value::as_str)
            .and_then(ShellSearchPolicy::parse)
        {
            cfg.shell_search_policy = policy;
        }
        cfg
    }
}

/// Extract global default permission effect (`allow` when absent).
#[must_use]
pub fn default_permission_effect_from_merged(merged: &Value) -> Effect {
    merged
        .get("permissions_policy")
        .and_then(|p| p.get("default_effect"))
        .and_then(Value::as_str)
        .and_then(Effect::parse)
        .unwrap_or(Effect::Allow)
}

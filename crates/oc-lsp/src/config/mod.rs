//! LSP configuration: a built-in server table merged with user config.
//!
//! There is deliberately no downloader. A built-in server is only usable when
//! its command resolves on `PATH` or in the project's `node_modules/.bin`;
//! otherwise the supervisor reports it as unavailable.

mod builtins;
mod root;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use builtins::builtin_servers;
pub(crate) use root::has_explicit_root_marker;
pub use root::{resolve_executable, resolve_root};

/// Maximum number of language-server clients one supervisor may keep alive.
pub const DEFAULT_MAX_SERVERS: usize = 4;
/// Global slot budget; heavy servers occupy two slots.
pub const GLOBAL_SLOT_BUDGET: usize = 6;
/// Servers that dominate memory and therefore cost two slots.
pub const HEAVY_SERVERS: &[&str] = &["rust", "jdtls", "kotlin-ls", "clangd", "csharp"];

/// One resolved LSP server definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LspServerConfig {
    /// Stable id used in the registry and event payloads.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Command and arguments. Empty means "not configured".
    #[serde(default)]
    pub command: Vec<String>,
    /// Extensions (`.rs`) or exact filenames (`Dockerfile`). Empty matches all
    /// files (upstream v2 semantics).
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Disabled servers are never spawned.
    #[serde(default)]
    pub disabled: bool,
    /// Environment variables merged over the inherited process environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// `initializationOptions` and `workspace/didChangeConfiguration` settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initialization: Option<Value>,
}

impl LspServerConfig {
    /// Whether this server is one of the memory-heavy ones.
    #[must_use]
    pub fn is_heavy(&self) -> bool {
        HEAVY_SERVERS.contains(&self.id.as_str())
    }

    /// Slot cost used by the supervisor's budget accounting.
    #[must_use]
    pub fn slot_cost(&self) -> usize {
        if self.is_heavy() { 2 } else { 1 }
    }

    /// Whether the file matches this server's extension/filename list.
    #[must_use]
    pub fn matches_file(&self, path: &Path) -> bool {
        if self.extensions.is_empty() {
            return true;
        }
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let extension = path
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy().to_ascii_lowercase()));
        self.extensions.iter().any(|candidate| {
            let candidate = candidate.to_ascii_lowercase();
            if candidate.starts_with('.') {
                extension.as_deref() == Some(candidate.as_str())
            } else {
                file_name == candidate
            }
        })
    }

    /// Resolve the command for `root`, returning an argv whose first element is
    /// an absolute executable path.
    pub fn resolve_command(&self, root: &Path) -> Result<Vec<String>, String> {
        let Some(program) = self.command.first() else {
            return Err("no command configured".into());
        };
        let executable = resolve_executable(program, root)
            .ok_or_else(|| format!("`{program}` was not found on PATH or in node_modules/.bin"))?;
        let mut argv = Vec::with_capacity(self.command.len());
        argv.push(executable.to_string_lossy().into_owned());
        argv.extend(self.command.iter().skip(1).cloned());
        Ok(argv)
    }
}

/// Supervisable LSP configuration.
#[derive(Debug, Clone)]
pub struct LspConfig {
    /// `lsp: false` turns the subsystem off.
    pub enabled: bool,
    /// Opt-in install manifest flag; the downloader itself is not implemented.
    pub install: bool,
    /// Maximum concurrent clients.
    pub max_servers: usize,
    /// Active server definitions in built-in table order, then custom ids.
    pub servers: Vec<LspServerConfig>,
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            install: false,
            max_servers: DEFAULT_MAX_SERVERS,
            servers: builtin_servers(),
        }
    }
}

impl LspConfig {
    /// Merge a top-level config document (`lsp`, `lsp_install`) over the
    /// built-in table.
    ///
    /// Accepted shapes:
    /// - `"lsp": false` / `true`
    /// - `"lsp": {"servers": {id: {...}}, "install": bool, "maxServers": n}`
    /// - `"lsp": {id: {...}}` (a bare server map, per docs/14)
    #[must_use]
    pub fn from_config(document: &Value) -> Self {
        let mut config = Self::default();

        match document.get("lsp") {
            Some(Value::Bool(false)) => config.enabled = false,
            Some(Value::Object(object)) => {
                config.enabled = object
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if let Some(install) = object.get("install").and_then(Value::as_bool) {
                    config.install = install;
                }
                if let Some(max) = object
                    .get("maxServers")
                    .or_else(|| object.get("max_servers"))
                    .and_then(Value::as_u64)
                {
                    config.max_servers = usize::try_from(max).unwrap_or(config.max_servers).max(1);
                }
                if let Some(servers) = object.get("servers").and_then(Value::as_object) {
                    config.merge_servers(servers);
                } else {
                    let looks_like_server = |value: &Value| {
                        let Some(entry) = value.as_object() else {
                            return false;
                        };
                        entry.contains_key("command")
                            || entry.contains_key("extensions")
                            || entry.contains_key("disabled")
                            || entry.contains_key("initialization")
                            || entry.contains_key("env")
                    };
                    let bare: serde_json::Map<String, Value> = object
                        .iter()
                        .filter(|(key, value)| {
                            !matches!(
                                key.as_str(),
                                "enabled" | "install" | "maxServers" | "max_servers"
                            ) && looks_like_server(value)
                        })
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect();
                    config.merge_servers(&bare);
                }
            }
            _ => {}
        }

        if let Some(servers) = document.get("lsp.servers").and_then(Value::as_object) {
            config.merge_servers(servers);
        }
        if let Some(install) = document.get("lsp_install").and_then(Value::as_bool) {
            config.install = install;
        }
        if download_disabled() {
            config.install = false;
        }
        config
    }

    /// Overlay configured servers by id.
    pub fn merge_servers(&mut self, servers: &serde_json::Map<String, Value>) {
        for (id, value) in servers {
            let Some(entry) = value.as_object() else {
                continue;
            };
            if let Some(existing) = self.servers.iter_mut().find(|server| server.id == *id) {
                merge_entry(existing, entry);
                continue;
            }
            let mut server = custom_server(id, entry);
            server.disabled = entry
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.servers.push(server);
        }
    }

    /// Look up a server by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&LspServerConfig> {
        self.servers.iter().find(|server| server.id == id)
    }

    /// Servers eligible for spawning (`disabled: false` and a non-empty
    /// command).
    #[must_use]
    pub fn active_servers(&self) -> Vec<&LspServerConfig> {
        self.servers
            .iter()
            .filter(|server| !server.disabled && !server.command.is_empty())
            .collect()
    }

    /// Servers matching `path`, in table order.
    #[must_use]
    pub fn servers_for_file(&self, path: &Path) -> Vec<&LspServerConfig> {
        self.active_servers()
            .into_iter()
            .filter(|server| server.matches_file(path))
            .collect()
    }
}

fn merge_entry(server: &mut LspServerConfig, entry: &serde_json::Map<String, Value>) {
    if let Some(argv) = entry.get("command").and_then(command_argv) {
        server.command = argv;
    }
    if let Some(extensions) = entry.get("extensions").and_then(Value::as_array) {
        server.extensions = extensions
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_ascii_lowercase)
            .collect();
    }
    if let Some(disabled) = entry.get("disabled").and_then(Value::as_bool) {
        server.disabled = disabled;
    }
    if let Some(env) = entry.get("env").and_then(Value::as_object) {
        for (key, value) in env {
            if let Some(value) = value.as_str() {
                server.env.insert(key.clone(), value.to_owned());
            }
        }
    }
    if let Some(initialization) = entry.get("initialization") {
        server.initialization = Some(initialization.clone());
    }
}

fn custom_server(id: &str, entry: &serde_json::Map<String, Value>) -> LspServerConfig {
    let command = entry
        .get("command")
        .and_then(command_argv)
        .unwrap_or_default();
    let extensions = entry
        .get("extensions")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default();
    let mut env = BTreeMap::new();
    if let Some(values) = entry.get("env").and_then(Value::as_object) {
        for (key, value) in values {
            if let Some(value) = value.as_str() {
                env.insert(key.clone(), value.to_owned());
            }
        }
    }
    LspServerConfig {
        id: id.to_owned(),
        name: entry
            .get("name")
            .and_then(Value::as_str)
            .map_or_else(|| id.to_owned(), str::to_owned),
        command,
        extensions,
        disabled: false,
        env,
        initialization: entry.get("initialization").cloned(),
    }
}

fn command_argv(value: &Value) -> Option<Vec<String>> {
    match value {
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        ),
        Value::String(text) => Some(text.split_whitespace().map(str::to_owned).collect()),
        _ => None,
    }
}

fn download_disabled() -> bool {
    std::env::var("OPENCODE_DISABLE_LSP_DOWNLOAD").is_ok_and(|value| {
        !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
    })
}

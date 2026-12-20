//! MCP manager state, connection lifecycle and tool cache.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use escape_config::ConfigService;
use escape_mcp::{
    ClientOptions, McpClient, McpConfig, McpError, McpServerConfig, McpStatus, McpTool,
};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::data::config_patch;

use super::catalog::counts;
use super::persist::{config_error, persist_server, read_lock, write_lock};

/// Connected catalog sizes returned by `POST …/connect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectCounts {
    /// Number of tools advertised by the server.
    pub tools: usize,
    /// Number of prompts advertised by the server.
    pub prompts: usize,
    /// Number of resources advertised by the server.
    pub resources: usize,
}

/// One server's connection slot.
#[derive(Clone)]
pub(super) enum ClientState {
    Disconnected,
    Connected(Arc<McpClient>),
    Failed { error: String },
    NeedsAuth,
}

/// Configured MCP servers plus their lazily created clients.
pub struct McpManager {
    servers: RwLock<BTreeMap<String, McpServerConfig>>,
    directory: PathBuf,
    /// Highest-precedence global config directory used by `PUT`/`DELETE`.
    config_dir: PathBuf,
    pub(super) clients: Mutex<HashMap<String, ClientState>>,
    connect_locks: RwLock<HashMap<String, Arc<Mutex<()>>>>,
    tool_cache: RwLock<Vec<(Arc<McpClient>, McpTool)>>,
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = read_lock(&self.servers).keys().cloned().collect();
        f.debug_struct("McpManager")
            .field("servers", &names)
            .field("directory", &self.directory)
            .field("config_dir", &self.config_dir)
            .finish_non_exhaustive()
    }
}

impl McpManager {
    /// Build a manager from an already parsed MCP document.
    ///
    /// Persistence goes to the process-resolved global config directory; use
    /// [`Self::with_config_dir`] to override it (tests, non-standard hosts).
    #[must_use]
    pub fn new(config: McpConfig, directory: impl Into<PathBuf>) -> Self {
        let directory = directory.into();
        let connect_locks = config
            .servers
            .keys()
            .map(|name| (name.clone(), Arc::new(Mutex::new(()))))
            .collect();
        Self {
            servers: RwLock::new(config.servers),
            directory,
            config_dir: config_patch::global_dir(),
            clients: Mutex::new(HashMap::new()),
            connect_locks: RwLock::new(connect_locks),
            tool_cache: RwLock::new(Vec::new()),
        }
    }

    /// Parse `mcp` from a merged configuration document.
    ///
    /// CLI wiring:
    /// `McpManager::from_config(services.config.as_ref(), &directory)?`.
    pub fn from_config(
        config: &ConfigService,
        directory: impl Into<PathBuf>,
    ) -> Result<Self, McpError> {
        let document = config
            .merged_arc()
            .get("mcp")
            .cloned()
            .unwrap_or(Value::Null);
        let mut manager = Self::new(McpConfig::from_value(&document)?, directory);
        if let Some(dir) = config.global_config_dir() {
            manager.config_dir = dir;
        }
        Ok(manager)
    }

    /// Override the directory receiving `mcp.servers.<name>` writes.
    #[must_use]
    pub fn with_config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config_dir = dir.into();
        self
    }

    /// Configured servers, keyed by name.
    #[must_use]
    pub fn servers(&self) -> BTreeMap<String, McpServerConfig> {
        read_lock(&self.servers).clone()
    }

    /// One configured server.
    #[must_use]
    pub fn server(&self, name: &str) -> Option<McpServerConfig> {
        read_lock(&self.servers).get(name).cloned()
    }

    fn connect_lock(&self, name: &str) -> Arc<Mutex<()>> {
        if let Some(lock) = read_lock(&self.connect_locks).get(name) {
            return Arc::clone(lock);
        }
        let mut locks = write_lock(&self.connect_locks);
        Arc::clone(
            locks
                .entry(name.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Connect, initialize and fetch all catalogs for `name`.
    ///
    /// A healthy existing client is reused, so repeated connects cannot spawn
    /// duplicate child processes.
    pub async fn connect(&self, name: &str) -> Result<ConnectCounts, McpError> {
        let config = read_lock(&self.servers)
            .get(name)
            .cloned()
            .ok_or_else(|| McpError::NotFound(name.to_owned()))?;
        if config.disabled() {
            return Err(McpError::NotConnected {
                server: name.to_owned(),
                reason: "disabled".to_owned(),
            });
        }
        let lock = self.connect_lock(name);
        let _guard = lock.lock().await;

        let existing = self.clients.lock().await.get(name).cloned();
        if let Some(ClientState::Connected(client)) = existing {
            if client.status() == McpStatus::Connected {
                self.rebuild_tool_cache().await;
                return Ok(counts(&client));
            }
            client.shutdown().await;
        }
        self.clients
            .lock()
            .await
            .insert(name.to_owned(), ClientState::Disconnected);

        let options = ClientOptions::new(self.directory.clone());
        let client = match McpClient::connect(name, &config, options).await {
            Ok(client) => Arc::new(client),
            Err(error) => {
                let state = match &error {
                    McpError::NeedsAuth { .. } => ClientState::NeedsAuth,
                    _ => ClientState::Failed {
                        error: error.to_string(),
                    },
                };
                self.clients.lock().await.insert(name.to_owned(), state);
                return Err(error);
            }
        };

        // `McpClient::connect` already refreshed `tools/list`; fetch the other
        // two catalogs so status counts and the resource route are populated.
        let mut refreshed = client.refresh_prompts().await.map(|_| ());
        if refreshed.is_ok() {
            refreshed = client.refresh_resources().await.map(|_| ());
        }
        if let Err(error) = refreshed {
            client.shutdown().await;
            self.clients.lock().await.insert(
                name.to_owned(),
                ClientState::Failed {
                    error: error.to_string(),
                },
            );
            return Err(error);
        }

        let counts = counts(&client);
        self.clients
            .lock()
            .await
            .insert(name.to_owned(), ClientState::Connected(Arc::clone(&client)));
        self.rebuild_tool_cache().await;
        Ok(counts)
    }

    /// Shut a connected client down and mark the server disconnected.
    pub async fn disconnect(&self, name: &str) {
        let lock = self.connect_lock(name);
        let _guard = lock.lock().await;
        let previous = self.clients.lock().await.remove(name);
        if let Some(ClientState::Connected(client)) = previous {
            client.shutdown().await;
        }
        self.clients
            .lock()
            .await
            .insert(name.to_owned(), ClientState::Disconnected);
        self.rebuild_tool_cache().await;
    }

    /// Add or replace a server, persisting `mcp.servers.<name>`.
    ///
    /// A replaced server's client is shut down; the new configuration takes
    /// effect on the next explicit connect.
    pub async fn put(&self, name: &str, config: Value) -> Result<(), McpError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(McpError::Config(
                "MCP server name must not be empty".to_owned(),
            ));
        }
        let parsed = McpServerConfig::from_value(&format!("mcp.servers.{name}"), &config)?;
        persist_server(&self.config_dir, name, Some(&config))
            .map_err(|error| config_error(&error))?;
        let previous = write_lock(&self.servers).insert(name.to_owned(), parsed);
        self.connect_lock(name);
        if previous.is_some() {
            self.disconnect(name).await;
        }
        Ok(())
    }

    /// Remove a server, persist the removal and shut its client down.
    ///
    /// Returns `false` when no such server is configured.
    pub async fn delete(&self, name: &str) -> Result<bool, McpError> {
        if !read_lock(&self.servers).contains_key(name) {
            return Ok(false);
        }
        persist_server(&self.config_dir, name, None).map_err(|error| config_error(&error))?;
        let _ = write_lock(&self.servers).remove(name);
        self.disconnect(name).await;
        let _ = write_lock(&self.connect_locks).remove(name);
        Ok(true)
    }

    /// Refresh the cached tool snapshot from connected clients.
    ///
    /// Call after any lifecycle or catalog refresh; connectors call it
    /// themselves. Errors are ignored: a stale catalog entry is dropped rather
    /// than keeping a tool from a client that no longer answers.
    pub async fn refresh_tool_cache(&self) {
        self.rebuild_tool_cache().await;
    }

    async fn rebuild_tool_cache(&self) {
        let order: Vec<String> = read_lock(&self.servers).keys().cloned().collect();
        let clients = self.clients.lock().await;
        let mut cache = Vec::new();
        for name in order {
            let Some(ClientState::Connected(client)) = clients.get(&name) else {
                continue;
            };
            if client.status() != McpStatus::Connected {
                continue;
            }
            for tool in client.tools() {
                cache.push((Arc::clone(client), tool));
            }
        }
        drop(clients);
        *write_lock(&self.tool_cache) = cache;
    }

    /// Snapshot of every tool on every connected server, in configuration
    /// order. Synchronous: the runtime calls this per execution.
    #[must_use]
    pub fn connected_tools(&self) -> Vec<(Arc<McpClient>, McpTool)> {
        read_lock(&self.tool_cache).clone()
    }

    /// Reconcile configured MCP servers after a live config hot-reload without
    /// restarting the server.
    pub async fn reconcile_config(&self, config: &ConfigService) -> Result<(), McpError> {
        let document = config
            .merged_arc()
            .get("mcp")
            .cloned()
            .unwrap_or(Value::Null);
        let parsed = McpConfig::from_value(&document)?;
        let mut to_disconnect = Vec::new();
        {
            let mut servers = write_lock(&self.servers);
            let old_names: Vec<String> = servers.keys().cloned().collect();
            for name in old_names {
                match parsed.servers.get(&name) {
                    None => {
                        servers.remove(&name);
                        to_disconnect.push(name);
                    }
                    Some(next) if servers.get(&name) != Some(next) => {
                        servers.insert(name.clone(), next.clone());
                        to_disconnect.push(name);
                    }
                    Some(_) => {}
                }
            }
            for (name, cfg) in parsed.servers {
                servers.entry(name).or_insert(cfg);
            }
        }
        for name in to_disconnect {
            self.disconnect(&name).await;
            let still_present = read_lock(&self.servers).contains_key(&name);
            if !still_present {
                let _ = write_lock(&self.connect_locks).remove(&name);
            }
        }
        self.rebuild_tool_cache().await;
        Ok(())
    }
}

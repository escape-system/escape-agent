//! Construction, atomic snapshot swapping, and zero-restart reload.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use tokio::sync::broadcast;

use crate::discovery::{self, Env};
use crate::free::{
    build_agents, collect_skill_roots, default_shell, global_permissions, visible_skill_roots,
};
use crate::loader::Loader;
use crate::merge::merge_documents;
use crate::tools_config::{ToolsConfig, default_permission_effect_from_merged};
use crate::{
    ConfigEntry, ConfigError, ConfigReloadEvent, ConfigService, ConfigSnapshot, LoadOptions,
    ModelsCell, commands, instructions, markdown_agents, normalize, permissions, schema, skills,
};

pub(super) fn now_ms() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn build_snapshot(options: &LoadOptions) -> Result<(ConfigSnapshot, Value), ConfigError> {
    let env = Env::new(&options.env);
    let directory = if options.directory.as_os_str().is_empty() {
        std::env::current_dir()?
    } else {
        options.directory.clone()
    };
    let discovery = discovery::discover(&directory, &env);

    let mut loader = Loader::new(&discovery, &env);
    loader.load_all();

    let Loader {
        entries,
        documents,
        mut diagnostics,
        ..
    } = loader;

    let mut permissions = global_permissions(&documents);
    permissions::expand_home(&mut permissions, &discovery.home);
    let (config_roots, extra_skill_roots) =
        collect_skill_roots(&entries, &documents, &discovery, &mut diagnostics);
    let skills = Arc::new(skills::discover(
        &config_roots,
        &extra_skill_roots,
        &discovery,
        &mut diagnostics,
    ));
    let commands = Arc::new(commands::discover(&config_roots, &mut diagnostics));
    let instructions = Arc::new(instructions::discover(
        &discovery.location,
        &mut diagnostics,
    ));
    let markdown_agents = markdown_agents::discover(&config_roots, &discovery, &mut diagnostics);

    let merged = merge_documents(&documents);
    let default_permission_effect = default_permission_effect_from_merged(&merged);
    let tools = ToolsConfig::from_merged(&merged);
    let (agents, default_agent) = build_agents(
        &documents,
        &permissions,
        &discovery.home,
        &markdown_agents,
        &mut diagnostics,
    );
    let skills_roots = visible_skill_roots(&config_roots, &extra_skill_roots);
    let mcp_servers = merged
        .get("mcp")
        .and_then(|mcp| mcp.get("servers"))
        .filter(|servers| servers.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let shell = merged
        .get("shell")
        .and_then(Value::as_str)
        .map_or_else(default_shell, str::to_owned);
    let model = merged.get("model").and_then(normalize::model_string);
    let models = merged
        .get("models")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    let snapshot = ConfigSnapshot {
        entries,
        documents,
        discovery,
        merged: Arc::new(merged),
        agents,
        default_agent,
        permissions,
        default_permission_effect,
        tools,
        diagnostics,
        skills_roots,
        skills,
        commands,
        instructions,
        mcp_servers,
        shell,
        model,
    };
    Ok((snapshot, models))
}

impl ConfigService {
    pub fn load(options: LoadOptions) -> Result<Self, ConfigError> {
        let (snapshot, models) = build_snapshot(&options)?;
        let (change_tx, _) = broadcast::channel(64);
        Ok(Self {
            options: RwLock::new(options),
            snapshot: RwLock::new(Arc::new(snapshot)),
            revision: AtomicU64::new(0),
            last_reload_at: AtomicI64::new(now_ms()),
            last_reload_source: RwLock::new("startup".to_owned()),
            change_tx,
            instruction_cache: RwLock::new(HashMap::new()),
            skill_cache: RwLock::new(HashMap::new()),
            command_cache: RwLock::new(HashMap::new()),
            legacy_cache: RwLock::new(None),
            models: RwLock::new(ModelsCell {
                value: models,
                revision: 0,
            }),
        })
    }

    /// Borrow the active immutable snapshot cheaply (`Arc::clone`).
    #[must_use]
    pub fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Current monotonic config revision (0 at startup, incremented on every reload).
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    /// Epoch milliseconds of the last config load/reload.
    #[must_use]
    pub fn last_reload_at(&self) -> i64 {
        self.last_reload_at.load(Ordering::Relaxed)
    }

    /// Label describing the origin of the last load/reload (`startup`, `patch`, `raw`, `watcher`, `rollback`, `manual`, `models`, `migrate`).
    #[must_use]
    pub fn last_reload_source(&self) -> String {
        self.last_reload_source
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Subscribe to live reload events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ConfigReloadEvent> {
        self.change_tx.subscribe()
    }

    /// Broadcast a reload event when the `models` cell is updated directly.
    pub(super) fn emit_reload(&self, source: &str, changed_keys: Vec<String>) -> ConfigReloadEvent {
        let rev = self.revision.fetch_add(1, Ordering::Relaxed) + 1;
        let at = now_ms();
        self.last_reload_at.store(at, Ordering::Relaxed);
        source.clone_into(
            &mut self
                .last_reload_source
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let event = ConfigReloadEvent {
            revision: rev,
            changed_keys,
            source: source.to_owned(),
            at,
        };
        let _ = self.change_tx.send(event.clone());
        event
    }

    /// Re-discover and re-parse all configuration sources from disk, swapping
    /// the live snapshot atomically with zero restart.
    pub fn reload_from_disk(&self, source: &str) -> Result<ConfigReloadEvent, ConfigError> {
        let options = self
            .options
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (new_snap, new_models) = build_snapshot(&options)?;
        let before = self.snapshot();
        let changed_keys = schema::diff_keys(&before.merged, &new_snap.merged);

        // Acquire `snapshot` -> `models` in the same lock order as `set_models`
        // so concurrent reloads and `PUT /api/config/models` never diverge.
        {
            let mut slot = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut models_slot = self
                .models
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Arc::new(new_snap);
            if models_slot.value != new_models {
                models_slot.value = new_models;
                models_slot.revision = models_slot.revision.wrapping_add(1);
            }
        }
        // Clear directory discovery caches so edited instructions/skills/commands appear immediately.
        self.invalidate_instructions();
        self.invalidate_skills();
        self.invalidate_commands();
        *self
            .legacy_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;

        Ok(self.emit_reload(source, changed_keys))
    }

    /// All config file paths monitored by the hot-reload watcher.
    #[must_use]
    pub fn watched_paths(&self) -> Vec<PathBuf> {
        let snap = self.snapshot();
        let mut paths = Vec::new();
        for dir in std::iter::once(&snap.discovery.global)
            .chain(snap.discovery.project.iter())
            .chain(std::iter::once(&snap.discovery.system))
        {
            for name in discovery::NAMES {
                paths.push(dir.join(name));
            }
        }
        if let Some(explicit) = &snap.discovery.explicit {
            paths.push(explicit.clone());
        }
        for path in &snap.discovery.direct {
            paths.push(path.clone());
        }
        paths
    }

    /// Environment map captured at load time (for legacy inspection/migration).
    #[must_use]
    pub fn load_env(&self) -> HashMap<String, String> {
        self.options
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .env
            .clone()
    }

    /// Documents and directories for `GET /api/config`, lowest priority first.
    #[must_use]
    pub fn entries(&self) -> Vec<ConfigEntry> {
        self.snapshot().entries.clone()
    }

    /// Share the merged configuration document cheaply (`Arc::clone`).
    #[must_use]
    pub fn merged_arc(&self) -> Arc<Value> {
        Arc::clone(&self.snapshot().merged)
    }

    /// Last-wins scalar merge with deep-merging of structured sections.
    #[must_use]
    pub fn merged(&self) -> Value {
        (*self.merged_arc()).clone()
    }
}

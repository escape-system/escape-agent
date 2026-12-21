//! Escape Agent configuration service: discovery, JSONC parsing, V1
//! normalization, layered deep merging, schema validation, rolling history,
//! legacy import, polling watcher, and zero-restart hot reload.
//!
//! Loading never fails because of a single document: unreadable or malformed
//! sources are skipped and recorded in [`ConfigService::diagnostics`]. There is
//! no network access and no implicit write to user configuration.

mod agents;
mod commands;
mod diagnostic;
mod discovery;
pub mod flags;
mod free;
pub mod history;
mod instructions;
mod jsonc;
pub mod legacy;
mod loader;
pub(crate) mod markdown;
mod markdown_agents;
mod merge;
mod normalize;
mod permissions;
mod scan;
pub mod schema;
mod service;
mod skills;
mod substitute;
pub mod tools_config;
pub mod updates;
pub mod watcher;
mod workspace;
mod workspace_manifest;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::broadcast;

pub use commands::CommandInfo;
pub use diagnostic::{Diagnostic, DiagnosticKind};
use discovery::Discovery;
pub use flags::{
    ComplexFlag, ComplexFlagPatch, DEFAULT_COMPLEX_LEVEL, ForemanFlag, ForemanFlagPatch, HeavyFlag,
    HeavyFlagPatch, MAX_COMPLEX_LEVEL, MAX_OVERRIDE_DEPTH, RootToolsMode, SessionFlags,
    SessionFlagsPatch,
};
pub use instructions::InstructionFile;
pub(crate) use jsonc::parse_jsonc;
/// Frontmatter reader shared with callers that validate a skill file before
/// writing it (`skill_lint`).
pub use markdown::{Parsed as MarkdownDocument, parse as parse_markdown};
pub use permissions::{
    Effect, PermissionRule, ShellSearchPolicy, evaluate_rules, evaluate_rules_with_default,
    wildcard_match,
};
pub use skills::{SkillInfo, SkillSource};
pub use tools_config::{OutputToolsConfig, ReadToolsConfig, SearchToolsConfig, ToolsConfig};
pub use updates::{
    DEFAULT_CHECK_INTERVAL_SECONDS, DEFAULT_DRAIN_GRACE_SECONDS, DEFAULT_HEALTH_TIMEOUT_SECONDS,
    DEFAULT_KEEP_BACKUPS, DEFAULT_UPDATE_REPO, MIN_CHECK_INTERVAL_SECONDS, UpdateApplyPolicy,
    UpdateChannel, UpdatesConfig,
};
pub use workspace::{
    WorkspaceError, WorkspaceRecipes, WorkspaceRepoRecipes, load_workspace_manifest,
    load_workspace_recipes,
};
pub use workspace_manifest::{
    DEFAULT_HEALTH_RETRIES, DEFAULT_HEALTH_TIMEOUT_MS, ServiceHealth, ServiceHooks,
    WorkspaceBudgets, WorkspaceManifest, WorkspaceRepo, WorkspaceService,
};

use agents::AgentState;
pub use agents::normalize_agent_id;

/// Event broadcast whenever configuration is reloaded or live-updated.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigReloadEvent {
    pub revision: u64,
    pub changed_keys: Vec<String>,
    pub source: String,
    pub at: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("configuration load failed: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct LoadOptions {
    pub directory: PathBuf,
    /// Environment overrides layered over the process environment. Tests use
    /// this instead of mutating global process state.
    pub env: HashMap<String, String>,
}

impl LoadOptions {
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            env: HashMap::new(),
        }
    }

    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Document,
    Directory,
}

/// One entry of `GET /api/config`, lowest to highest priority.
#[derive(Debug, Clone)]
pub struct ConfigEntry {
    pub kind: EntryKind,
    /// Filesystem path; absent for inline content.
    pub path: Option<String>,
    /// Normalized document for [`EntryKind::Document`]. Directory entries use
    /// `Value::Null`; serialization emits only `type` and `path` for them.
    pub info: Value,
}

impl ConfigEntry {
    #[must_use]
    pub fn document(path: Option<String>, info: Value) -> Self {
        Self {
            kind: EntryKind::Document,
            path,
            info,
        }
    }

    #[must_use]
    pub fn directory(path: impl Into<String>) -> Self {
        Self {
            kind: EntryKind::Directory,
            path: Some(path.into()),
            info: Value::Null,
        }
    }

    /// Wire representation: `{type:"document",path?,info}` or
    /// `{type:"directory",path}`.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        match self.kind {
            EntryKind::Document => {
                map.insert("type".to_owned(), Value::String("document".to_owned()));
                if let Some(path) = &self.path {
                    map.insert("path".to_owned(), Value::String(path.clone()));
                }
                map.insert("info".to_owned(), self.info.clone());
            }
            EntryKind::Directory => {
                map.insert("type".to_owned(), Value::String("directory".to_owned()));
                if let Some(path) = &self.path {
                    map.insert("path".to_owned(), Value::String(path.clone()));
                }
            }
        }
        Value::Object(map)
    }
}

impl Serialize for ConfigEntry {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.to_value().serialize(serializer)
    }
}

/// Immutable parsed snapshot swapped atomically on every live reload.
#[derive(Debug, Clone)]
pub struct ConfigSnapshot {
    pub(crate) entries: Vec<ConfigEntry>,
    pub(crate) documents: Vec<Value>,
    pub(crate) discovery: Discovery,
    pub(crate) merged: Arc<Value>,
    pub(crate) agents: Vec<AgentState>,
    pub(crate) default_agent: String,
    pub(crate) permissions: Vec<PermissionRule>,
    pub(crate) default_permission_effect: Effect,
    pub(crate) tools: ToolsConfig,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) skills_roots: Vec<PathBuf>,
    pub(crate) skills: Arc<Vec<SkillInfo>>,
    pub(crate) commands: Arc<Vec<CommandInfo>>,
    pub(crate) instructions: Arc<Vec<InstructionFile>>,
    pub(crate) mcp_servers: Value,
    pub(crate) shell: String,
    pub(crate) model: Option<String>,
}

impl ConfigSnapshot {
    /// Merged configuration document.
    #[must_use]
    pub fn merged(&self) -> &Value {
        &self.merged
    }

    /// Extracted live `tools` configuration.
    #[must_use]
    pub fn tools(&self) -> &ToolsConfig {
        &self.tools
    }

    /// Default permission effect when no rule matches (`allow` by default).
    #[must_use]
    pub fn default_permission_effect(&self) -> Effect {
        self.default_permission_effect
    }
}

#[derive(Debug)]
pub struct ConfigService {
    options: RwLock<LoadOptions>,
    snapshot: RwLock<Arc<ConfigSnapshot>>,
    revision: AtomicU64,
    last_reload_at: AtomicI64,
    last_reload_source: RwLock<String>,
    change_tx: broadcast::Sender<ConfigReloadEvent>,
    instruction_cache: RwLock<HashMap<String, Arc<Vec<InstructionFile>>>>,
    skill_cache: RwLock<HashMap<String, Arc<Vec<SkillInfo>>>>,
    command_cache: RwLock<HashMap<String, Arc<Vec<CommandInfo>>>>,
    legacy_cache: RwLock<Option<legacy::LegacyStatus>>,
    /// Owned `models` control-plane section. Seeded from the merged document at
    /// load/reload and replaced by `PUT /api/config/models`.
    models: RwLock<ModelsCell>,
}

/// One immutable revision of the `models` section.
#[derive(Debug, Clone)]
pub(crate) struct ModelsCell {
    pub(crate) value: Value,
    pub(crate) revision: u64,
}

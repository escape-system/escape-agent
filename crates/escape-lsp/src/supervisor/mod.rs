//! Supervisor: lazy, bounded, keyed language-server lifecycle.
//!
//! One client per `(server_id, canonical_root)`. Spawns are shared between
//! concurrent callers, failures back off exponentially, and idle clients are
//! evicted under a slot budget that charges heavy servers twice.

mod dispatch;
mod lifecycle;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, Shared};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, broadcast, watch};

use crate::LspEvent;
use crate::client::{DIAGNOSTICS_WAIT, INIT_TIMEOUT, LspClient, REQUEST_TIMEOUT};
use crate::config::{GLOBAL_SLOT_BUDGET, LspConfig};
use crate::error::LspError;

/// Supervisor tuning knobs. Defaults follow docs/11-lsp.md.
#[derive(Debug, Clone)]
pub struct SupervisorOptions {
    /// Maximum concurrent clients.
    pub max_servers: usize,
    /// Global slot budget (heavy servers cost two).
    pub slot_budget: usize,
    /// `initialize` timeout.
    pub init_timeout: Duration,
    /// Idle clients are evicted after this long.
    pub idle_ttl: Duration,
    /// Sweep cadence.
    pub sweep_interval: Duration,
    /// Exponential backoff schedule for crashed servers.
    pub backoff: [Duration; 3],
    /// Per-request timeout for tool operations.
    pub request_timeout: Duration,
    /// Diagnostics wait budget after `didOpen`/`didChange`.
    pub diagnostics_wait: Duration,
    /// Start the background idle sweeper (requires a Tokio runtime).
    pub start_sweeper: bool,
}

impl Default for SupervisorOptions {
    fn default() -> Self {
        Self {
            max_servers: 4,
            slot_budget: GLOBAL_SLOT_BUDGET,
            init_timeout: INIT_TIMEOUT,
            idle_ttl: Duration::from_secs(10 * 60),
            sweep_interval: Duration::from_secs(60),
            backoff: [
                Duration::from_secs(60),
                Duration::from_secs(5 * 60),
                Duration::from_secs(15 * 60),
            ],
            request_timeout: REQUEST_TIMEOUT,
            diagnostics_wait: DIAGNOSTICS_WAIT,
            start_sweeper: true,
        }
    }
}

/// `(server id, canonical root)` slot key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerKey {
    /// Server id (`rust`, `typescript`, …).
    pub server_id: String,
    /// Canonical project root the client serves.
    pub root: PathBuf,
}

/// Status row for `GET /api/lsp`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LspStatus {
    /// Server id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Canonical root.
    pub root: String,
    /// `connected`, `starting` or `error`.
    pub status: &'static str,
    /// Resident set size when the platform exposes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
}

pub(super) type SpawnFuture = Shared<BoxFuture<'static, Result<Arc<LspClient>, Arc<LspError>>>>;

#[derive(Debug)]
pub(super) enum SlotState {
    Cold,
    Spawning(SpawnFuture),
    Ready {
        client: Arc<LspClient>,
        ready_at: Instant,
    },
    Broken {
        until: Instant,
        failures: u32,
        permanent: bool,
        reason: String,
    },
}

/// Structured result returned for `lsp_diagnostics` tool invocations.
#[derive(Debug, Clone)]
pub struct DiagnosticsReport {
    /// Cached or freshly fetched diagnostics JSON array (`[]` when empty/unbacked).
    pub diagnostics: Value,
    /// Active server status: `"ready"`, `"not_configured"`, `"binary_missing"`,
    /// `"backoff"`, `"disabled"`, or `"error"`.
    pub server_state: &'static str,
    /// Actionable note when no live LSP server could inspect the file.
    pub note: Option<String>,
}

#[derive(Debug)]
pub(super) struct Slot {
    pub(super) key: ServerKey,
    pub(super) name: String,
    pub(super) cost: usize,
    pub(super) failures: AtomicU32,
    pub(super) state: AsyncMutex<SlotState>,
}

impl Slot {
    pub(super) fn new(key: ServerKey, name: String, cost: usize) -> Self {
        Self {
            key,
            name,
            cost,
            failures: AtomicU32::new(0),
            state: AsyncMutex::new(SlotState::Cold),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Budget {
    pub(super) clients: usize,
    pub(super) slots: usize,
}

pub(super) struct Inner {
    pub(super) config: RwLock<LspConfig>,
    pub(super) workspace_root: PathBuf,
    pub(super) options: SupervisorOptions,
    pub(super) max_servers: AtomicUsize,
    pub(super) slots: Mutex<HashMap<ServerKey, Arc<Slot>>>,
    pub(super) budget: Mutex<Budget>,
    pub(super) events: broadcast::Sender<LspEvent>,
    pub(super) shutting_down: AtomicBool,
    pub(super) generation: watch::Sender<u64>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspSupervisorInner")
            .field("workspace_root", &self.workspace_root)
            .field("slots", &self.slots.lock().len())
            .finish_non_exhaustive()
    }
}

/// Keyed language-server supervisor.
#[derive(Clone)]
pub struct LspSupervisor {
    pub(super) inner: Arc<Inner>,
}

impl std::fmt::Debug for LspSupervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.inner, f)
    }
}

impl LspSupervisor {
    /// Create a supervisor with configuration-derived `max_servers`.
    #[must_use]
    pub fn new(config: LspConfig, workspace_root: impl Into<PathBuf>) -> Self {
        let options = SupervisorOptions {
            max_servers: config.max_servers.max(1),
            ..SupervisorOptions::default()
        };
        Self::with_options(config, workspace_root, options)
    }

    /// Create a supervisor with explicit tuning (tests use short timeouts).
    #[must_use]
    pub fn with_options(
        mut config: LspConfig,
        workspace_root: impl Into<PathBuf>,
        options: SupervisorOptions,
    ) -> Self {
        let workspace_root = canonical_or_owned(&workspace_root.into());
        let max_servers = options.max_servers.max(1);
        config.max_servers = max_servers;
        let (events, _) = broadcast::channel(256);
        let (generation, _) = watch::channel(0_u64);
        let inner = Arc::new(Inner {
            config: RwLock::new(config),
            workspace_root,
            max_servers: AtomicUsize::new(max_servers),
            options,
            slots: Mutex::new(HashMap::new()),
            budget: Mutex::new(Budget::default()),
            events,
            shutting_down: AtomicBool::new(false),
            generation,
        });
        if inner.options.start_sweeper {
            lifecycle::spawn_sweeper(Arc::downgrade(&inner), inner.options.sweep_interval);
        }
        Self { inner }
    }

    /// Subscribe to `lsp.updated` / `lsp.client.diagnostics` events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<LspEvent> {
        self.inner.events.subscribe()
    }

    /// Canonical workspace root.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.inner.workspace_root
    }

    /// Configuration snapshot.
    #[must_use]
    pub fn config(&self) -> LspConfig {
        self.inner.config.read().clone()
    }

    /// Whether LSP is enabled in configuration.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.config.read().enabled
    }

    /// Replace configuration and drop every client.
    pub async fn reload(&self, config: LspConfig) {
        self.shutdown_all().await;
        self.inner
            .max_servers
            .store(config.max_servers.max(1), Ordering::Release);
        *self.inner.config.write() = config;
        self.inner.shutting_down.store(false, Ordering::Release);
        let _ = self.inner.events.send(LspEvent::Updated);
    }

    /// Restart every client with the supplied configuration (or the current
    /// snapshot when `None`).
    ///
    /// `shutdown_all` drains every slot, which clears the per-client
    /// diagnostics caches; the next file touch spawns a fresh client.
    pub async fn reload_config(&self, config: Option<LspConfig>) {
        let config = config.unwrap_or_else(|| self.config());
        self.reload(config).await;
    }

    /// Registry snapshot for `GET /api/lsp`.
    pub async fn statuses(&self) -> Vec<LspStatus> {
        let config = self.config();
        let slots: Vec<Arc<Slot>> = self.inner.slots.lock().values().cloned().collect();
        let mut statuses = Vec::with_capacity(slots.len());
        for slot in slots {
            let state = slot.state.lock().await;
            let status = match &*state {
                SlotState::Ready { client, .. } if !client.is_exited() => "connected",
                SlotState::Ready { .. } | SlotState::Broken { .. } => "error",
                SlotState::Spawning(_) | SlotState::Cold => "starting",
            };
            statuses.push(LspStatus {
                id: slot.key.server_id.clone(),
                name: config
                    .get(&slot.key.server_id)
                    .map_or_else(|| slot.name.clone(), |server| server.name.clone()),
                root: slot.key.root.to_string_lossy().into_owned(),
                status,
                rss_bytes: None,
            });
        }
        statuses.sort_by(|left, right| {
            left.id
                .cmp(&right.id)
                .then_with(|| left.root.cmp(&right.root))
        });
        statuses
    }
}

pub(super) fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

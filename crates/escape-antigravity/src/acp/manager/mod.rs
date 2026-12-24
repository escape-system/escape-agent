//! High-level ToS-safe Antigravity ACP control-plane manager.
//!
//! Coordinates the explicit [`AntigravityInstaller`], isolated
//! [`AntigravityProfile`], shared multi-session [`AcpClient`] lifecycle,
//! serialized prompt execution, `escape-agent mcp` stdio bridge config, client-side
//! permission policy & interactive `ask_question` round-trips, notification
//! normalization (`ReadRepair`, `UpdateStepsPlanNormalizer`), SQLite turn
//! outcome classification, and isolated `agy usage --json` reporting.

mod attachments;
mod auth_ops;
mod handler;
mod models;
mod pool;
mod session_ops;
mod types;
mod usage_ops;

pub use attachments::prepare_prompt_blocks;
pub use types::{
    AcpManagerEvent, AcpMcpBridgeTarget, AcpProfileSnapshot, AcpPromptOutcome, AcpSessionPolicy,
    AcpSessionSummary, AntigravityAcpConfig, AntigravityAcpStatus, AuthFlowSnapshot,
    AuthProgressStatus, PendingPermissionSnapshot, PendingQuestionSnapshot,
    PermissionChoiceSnapshot, PromptAttachment,
};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::{Mutex, RwLock, broadcast, mpsc, oneshot};

use super::discovery::{AntigravityRuntime, RuntimeDiscovery, RuntimeVersion};
use super::error::{AcpError, Result};
use super::install::{AntigravityInstaller, InstallerConfig};
use super::normalize::{ReadRepair, UpdateStepsPlanNormalizer, normalize_session_update_in_roots};
use super::process::RuntimeProcess;
use super::profile::{
    AntigravityAuthConfig, AntigravityAuthMethod, AntigravityProfile, CodeLoginProcess,
    ManagedPath, PendingOAuthAuthorization, antigravity_managed_path,
};
use super::session::{AcpClient, AcpClientOptions, SessionUpdateEvent};
use super::usage::AntigravityUsageReport;
use handler::{ManagerClientHandler, SharedRouterState, serialize_session_update};

pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(45);
const EVENT_BUS_CAPACITY: usize = 4096;

pub(super) struct LiveRuntime {
    pub(super) client: Arc<AcpClient>,
    pub(super) _runtime: AntigravityRuntime,
}

pub(super) struct ActiveAuthState {
    pub(super) flow: AuthFlowSnapshot,
    pub(super) login_proc: Option<CodeLoginProcess>,
    pub(super) pending: Option<PendingOAuthAuthorization>,
}

/// Shared coordinator managing the ToS-safe `agy acp` process, isolated profile,
/// managed installs, login flow, explicit quota refreshes, and active sessions.
pub struct AntigravityAcpManager {
    config: AntigravityAcpConfig,
    profile: std::sync::RwLock<AntigravityProfile>,
    pool: std::sync::RwLock<pool::AcpPoolState>,
    installer: AntigravityInstaller,
    auth_config: RwLock<AntigravityAuthConfig>,
    live: Mutex<Option<LiveRuntime>>,
    prompt_lock: Mutex<()>,
    switch_lock: Mutex<()>,
    shared: Arc<SharedRouterState>,
    auth_state: Mutex<ActiveAuthState>,
    latest_usage: RwLock<Option<AntigravityUsageReport>>,
    discovered_models: std::sync::RwLock<Vec<escape_llm::ModelInfo>>,
    mcp_bridge: std::sync::RwLock<Option<AcpMcpBridgeTarget>>,
    pump_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pump_flush_tx: std::sync::Mutex<Option<mpsc::UnboundedSender<oneshot::Sender<()>>>>,
}

impl std::fmt::Debug for AntigravityAcpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let gemini_home = self.profile().gemini_home;
        f.debug_struct("AntigravityAcpManager")
            .field("state_dir", &self.config.state_dir)
            .field("managed_dir", &self.config.managed_dir)
            .field("gemini_home", &gemini_home)
            .finish_non_exhaustive()
    }
}

impl AntigravityAcpManager {
    /// Builds a new manager without downloading binaries or probing accounts automatically.
    #[must_use]
    pub fn new(config: AntigravityAcpConfig) -> Self {
        let pool_state = pool::AcpPoolState::load(&config.state_dir, &config.profile_id);
        let profile =
            AntigravityProfile::for_instance(&config.state_dir, &pool_state.active_profile_id);
        let (initial_method, initial_gcp_project, initial_gcp_location) = pool_state
            .records
            .iter()
            .find(|r| r.id == pool_state.active_profile_id)
            .map_or_else(
                || {
                    (
                        AntigravityAuthMethod::OAuthPersonal,
                        String::new(),
                        String::new(),
                    )
                },
                |r| (r.auth_method, r.gcp_project.clone(), r.gcp_location.clone()),
            );
        let initial_usage = pool_state
            .usages
            .get(&pool_state.active_profile_id)
            .cloned();
        let mut install_cfg = InstallerConfig::new(config.managed_dir.clone());
        install_cfg
            .manifest_base_url
            .clone_from(&config.manifest_base_url);
        install_cfg.min_free_bytes = config.min_free_bytes;
        install_cfg.skip_official_url_check = config.skip_official_url_check;
        for (k, v) in &config.extra_env {
            install_cfg.extra_env.insert(k.clone(), v.clone());
        }
        let installer = AntigravityInstaller::new(install_cfg);
        let (events_tx, _) = broadcast::channel(EVENT_BUS_CAPACITY);
        let shared = Arc::new(SharedRouterState {
            sessions: RwLock::new(HashMap::new()),
            suppressed_sessions: std::sync::RwLock::new(HashMap::new()),
            active_turn_sessions: std::sync::RwLock::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            pending_permission_snapshots: Mutex::new(HashMap::new()),
            pending_questions: Mutex::new(HashMap::new()),
            pending_question_snapshots: Mutex::new(HashMap::new()),
            read_repair: Mutex::new(ReadRepair::new()),
            plan_normalizer: Mutex::new(UpdateStepsPlanNormalizer::new()),
            next_id: AtomicU64::new(0),
            events_tx,
        });
        Self {
            config,
            profile: std::sync::RwLock::new(profile),
            pool: std::sync::RwLock::new(pool_state),
            installer,
            auth_config: RwLock::new(AntigravityAuthConfig {
                auth_method: initial_method,
                gcp_project: initial_gcp_project,
                gcp_location: initial_gcp_location,
                ..AntigravityAuthConfig::default()
            }),
            live: Mutex::new(None),
            prompt_lock: Mutex::new(()),
            switch_lock: Mutex::new(()),
            shared,
            auth_state: Mutex::new(ActiveAuthState {
                flow: AuthFlowSnapshot {
                    status: AuthProgressStatus::Idle,
                    method: initial_method,
                    auth_url: None,
                    redirect_kind: None,
                    error: None,
                },
                login_proc: None,
                pending: None,
            }),
            latest_usage: RwLock::new(initial_usage),
            discovered_models: std::sync::RwLock::new(Vec::new()),
            mcp_bridge: std::sync::RwLock::new(None),
            pump_task: Mutex::new(None),
            pump_flush_tx: std::sync::Mutex::new(None),
        }
    }

    /// Subscribes to normalized ACP session, permission, question, and turn events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<AcpManagerEvent> {
        self.shared.events_tx.subscribe()
    }

    /// Configures the local server bridge target passed to spawned `escape-agent mcp` stdio helpers.
    pub fn set_mcp_bridge(&self, target: AcpMcpBridgeTarget) {
        *self
            .mcp_bridge
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(target);
    }

    /// Current MCP bridge target, if configured by a host server.
    #[must_use]
    pub fn mcp_bridge(&self) -> Option<AcpMcpBridgeTarget> {
        self.mcp_bridge
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Active isolated profile descriptor.
    #[must_use]
    pub fn profile(&self) -> AntigravityProfile {
        self.profile
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Reads a managed path inside this manager's active isolated profile without following symlinks.
    #[must_use]
    pub fn managed_path(&self, segments: &[&str], expect_file: bool) -> Option<ManagedPath> {
        antigravity_managed_path(&self.profile().gemini_home, segments, expect_file)
    }

    /// Current status snapshot (safe & non-mutating: resolves binary version only).
    pub async fn status(&self) -> AntigravityAcpStatus {
        let runtime = self.resolve_runtime().await.ok();
        let connected = self
            .live
            .lock()
            .await
            .as_ref()
            .is_some_and(|l| !l.client.is_closed());
        let auth_cfg = self.auth_config.read().await.clone();
        let signed_in = self.is_signed_in(&auth_cfg);
        let install = self.installer.state().await;
        let auth_flow = self.auth_state.lock().await.flow.clone();
        let sessions = self.list_active_sessions().await;
        let pending_permissions = self
            .shared
            .pending_permission_snapshots
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        let pending_questions = self
            .shared
            .pending_question_snapshots
            .lock()
            .await
            .values()
            .cloned()
            .collect();
        let usage = self.latest_usage.read().await.clone();
        let active_profile_id = self.active_profile_id();
        let profiles = self.list_profiles();

        AntigravityAcpStatus {
            available: runtime.is_some(),
            executable: runtime.as_ref().map(|r| r.program.clone()),
            source: runtime.as_ref().map(|r| r.source),
            version: runtime.as_ref().map(|r| r.version.to_string()),
            connected,
            signed_in,
            auth_method: auth_cfg.auth_method,
            install,
            auth_flow,
            sessions,
            pending_permissions,
            pending_questions,
            usage,
            active_profile_id,
            profiles,
        }
    }

    /// Cleanly terminates active sessions, login processes, and the managed child runtime.
    pub async fn shutdown(&self) {
        self.cancel_auth().await;
        self.shared.clear_all_pending().await;
        if let Some(handle) = self.pump_task.lock().await.take() {
            handle.abort();
        }
        *self
            .pump_flush_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let live = self.live.lock().await.take();
        if let Some(live) = live {
            match Arc::try_unwrap(live.client) {
                Ok(client) => client.shutdown().await,
                Err(shared) => shared.close().await,
            }
        }
        self.shared.sessions.write().await.clear();
        self.shared.clear_suppressed();
    }

    pub(super) async fn list_active_sessions(&self) -> Vec<AcpSessionSummary> {
        self.shared
            .sessions
            .read()
            .await
            .iter()
            .map(|(id, entry)| entry.summary(id))
            .collect()
    }

    pub(super) async fn resolve_runtime(&self) -> Result<AntigravityRuntime> {
        let discovery = RuntimeDiscovery {
            configured: self.config.configured_binary.clone(),
            managed: self.installer.resolve_active().map(|(p, _)| p),
            minimum: None,
        };
        let resolved = discovery.resolve().await?;
        if resolved.version < RuntimeVersion::new(1, 5, 1) {
            return Err(AcpError::RuntimeTooOld {
                found: resolved.version,
                minimum: RuntimeVersion::new(1, 5, 1),
            });
        }
        Ok(resolved)
    }

    pub(super) async fn ensure_connected(&self, cwd: &Path) -> Result<Arc<AcpClient>> {
        let mut live_guard = self.live.lock().await;
        if let Some(existing) = live_guard.as_ref()
            && !existing.client.is_closed()
        {
            return Ok(Arc::clone(&existing.client));
        }

        let runtime = self.resolve_runtime().await?;
        let auth = self.auth_config.read().await.clone();
        let profile = self.profile();
        profile.prepare(&auth, self.config.user_home.as_deref())?;
        let log_path = profile.acp_dir.join("acp.log");
        // Truncate prior run log so MCP settle detection never reads a stale port.
        let _ = std::fs::remove_file(&log_path);
        let args = profile.acp_args(Some(&log_path));
        let mut env = profile.child_env(&auth, true);
        env.extend(self.config.extra_env.iter().cloned());

        let process = RuntimeProcess::spawn_with_args(&runtime, cwd, &args, &env)?;
        let handler = Arc::new(ManagerClientHandler {
            shared: Arc::clone(&self.shared),
        });
        let options = AcpClientOptions {
            read_text_file: self.config.client_file_reads,
            write_text_file: false,
            terminal: false,
            auth_terminal: false,
            auth_url_tx: None,
        };
        let respawned_from_dead = live_guard.is_some();
        let client = Arc::new(
            AcpClient::connect_with_options(process, handler, CONNECT_TIMEOUT, options).await?,
        );
        // Any in-memory sessions or pending prompts from a dead child process are invalid on the new runtime.
        self.shared.clear_all_pending().await;
        let stale_session_ids: Vec<String> = self
            .shared
            .sessions
            .write()
            .await
            .drain()
            .map(|(id, _)| id)
            .collect();
        self.shared.clear_suppressed();
        if !stale_session_ids.is_empty() {
            let mut repair = self.shared.read_repair.lock().await;
            let mut normalizer = self.shared.plan_normalizer.lock().await;
            for session_id in &stale_session_ids {
                repair.reset_session(session_id);
                normalizer.reset_session(session_id);
            }
        }
        if respawned_from_dead || !stale_session_ids.is_empty() {
            tracing::warn!(
                respawned = respawned_from_dead,
                invalidated_sessions = ?stale_session_ids,
                "ACP runtime respawned after child exit; cleared prior in-memory sessions and pending prompts"
            );
            for session_id in stale_session_ids {
                self.shared.emit(AcpManagerEvent::SessionUpdate {
                    session_id,
                    update: serde_json::json!({
                        "sessionUpdate": "notice",
                        "level": "warning",
                        "code": "runtime_respawned",
                        "message": "Antigravity ACP runtime respawned after exiting; prior in-memory session state and pending prompts were cleared.",
                    }),
                });
            }
        }
        self.spawn_update_pump(&client).await;
        let client_ret = Arc::clone(&client);
        *live_guard = Some(LiveRuntime {
            client,
            _runtime: runtime,
        });
        Ok(client_ret)
    }

    pub(super) async fn flush_update_pump(&self) {
        let tx = self
            .pump_flush_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(tx) = tx else {
            return;
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        if tx.send(ack_tx).is_ok() {
            let _ = tokio::time::timeout(CONNECT_TIMEOUT, ack_rx).await;
        }
    }

    async fn spawn_update_pump(&self, client: &Arc<AcpClient>) {
        if let Some(old) = self.pump_task.lock().await.take() {
            old.abort();
        }
        let mut rx = client.subscribe();
        let (flush_tx, mut flush_rx) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
        *self
            .pump_flush_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(flush_tx);
        let shared = Arc::clone(&self.shared);
        let handle = tokio::spawn(async move {
            let mut flush_closed = false;
            loop {
                tokio::select! {
                    biased;
                    res = rx.recv() => {
                        match res {
                            Ok(event) => process_session_update(&shared, event).await,
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "ACP session update pump lagged behind broadcast channel; re-emitting pending snapshots"
                                );
                                let _ = shared.reemit_pending_snapshots(None).await;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    maybe_ack = flush_rx.recv(), if !flush_closed => {
                        if let Some(ack) = maybe_ack {
                            let mut lagged = false;
                            loop {
                                match rx.try_recv() {
                                    Ok(event) => process_session_update(&shared, event).await,
                                    Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                                        lagged = true;
                                        tracing::warn!(
                                            skipped,
                                            "ACP session update pump lagged while flushing; continuing"
                                        );
                                    }
                                    Err(
                                        broadcast::error::TryRecvError::Empty
                                        | broadcast::error::TryRecvError::Closed,
                                    ) => break,
                                }
                            }
                            if lagged {
                                let _ = shared.reemit_pending_snapshots(None).await;
                            }
                            let _ = ack.send(());
                        } else {
                            flush_closed = true;
                        }
                    }
                }
            }
        });
        *self.pump_task.lock().await = Some(handle);
    }
}

async fn process_session_update(shared: &Arc<SharedRouterState>, event: SessionUpdateEvent) {
    let SessionUpdateEvent { session_id, update } = event;
    if shared.is_suppressed(&session_id) {
        return;
    }
    let step_out = shared
        .plan_normalizer
        .lock()
        .await
        .process(&session_id, update);
    let Some(next) = step_out else {
        return;
    };
    let repaired = shared.read_repair.lock().await.repair(&session_id, next);
    let roots: Vec<PathBuf> = shared
        .sessions
        .read()
        .await
        .get(&session_id)
        .map(|entry| vec![entry.cwd.clone()])
        .unwrap_or_default();
    let normalized = match tokio::task::spawn_blocking(move || {
        normalize_session_update_in_roots(repaired, &roots)
    })
    .await
    {
        Ok(normalized) => normalized,
        Err(error) => {
            tracing::warn!(session_id, %error, "blocking ACP update normalization failed");
            return;
        }
    };
    if let Some(val) = serialize_session_update(&normalized) {
        shared.emit(AcpManagerEvent::SessionUpdate {
            session_id,
            update: val,
        });
    }
}

//! Managed lifecycle coordinator (install, uninstall, isolated profiles,
//! interactive PTY sign-in, and quota snapshots) shared across all
//! non-Antigravity external agents.
//!
//! Disk state (`active.json`, `.install-complete.json`, `profiles.json`) and
//! `which("npm")` lookups are cached in memory and invalidated strictly on
//! mutation, eliminating redundant sync I/O on polling hot paths.

mod auth_ops;
mod auth_runner;
mod http;
mod install_ops;
mod installer;
mod npm_install;
mod overlay;
mod parser;
mod profiles;
mod registry_install;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use escape_types::{
    ExternalAgentAuthFlowState, ExternalAgentAuthFlowStatus, ExternalAgentDescriptor,
    ExternalAgentInstallPhase, ExternalAgentInstallState, ExternalAgentProfileSummary,
    ExternalAgentUsageSnapshot,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::acp::error::Result;

const EVENT_BUS_CAPACITY: usize = 128;
const NPM_PROBE_TTL: Duration = Duration::from_secs(30);

pub(super) use parser::normalize_version_banner;

/// Normalized lifecycle events published for SSE projection.
#[derive(Debug, Clone)]
pub enum ExternalAgentLifecycleEvent {
    InstallUpdated {
        agent_id: String,
        provider_id: String,
        install: ExternalAgentInstallState,
    },
    AuthUpdated {
        agent_id: String,
        provider_id: String,
        auth_flow: ExternalAgentAuthFlowState,
    },
    ProfilesUpdated {
        agent_id: String,
        provider_id: String,
        profiles: Vec<ExternalAgentProfileSummary>,
        active_profile_id: Option<String>,
    },
    UsageUpdated {
        agent_id: String,
        provider_id: String,
        usage: ExternalAgentUsageSnapshot,
    },
}

#[derive(Default)]
enum CachedManaged {
    #[default]
    Unknown,
    Absent,
    Present(installer::ManagedBinaryInfo),
}

#[derive(Default)]
struct AgentRuntimeSlot {
    generation: u64,
    active_managed: CachedManaged,
    profile_store: Option<profiles::ProfileStore>,
    install_state: Option<ExternalAgentInstallState>,
    install_cancel: Option<CancellationToken>,
    auth_state: Option<ExternalAgentAuthFlowState>,
    auth_cancel: Option<CancellationToken>,
    auth_pty: Option<auth_runner::ActiveLoginPty>,
    usage: Option<ExternalAgentUsageSnapshot>,
}

/// Manages isolated runtime installs, profiles, and official sign-in processes.
pub struct ExternalAgentLifecycleManager {
    managed_root: PathBuf,
    registry_url: String,
    npm_override: Option<PathBuf>,
    npm_cache: Mutex<Option<(Instant, Option<PathBuf>)>>,
    min_free_bytes: u64,
    login_ptys: Arc<escape_pty::PtyManager>,
    slots: Mutex<HashMap<String, Arc<Mutex<AgentRuntimeSlot>>>>,
    events: broadcast::Sender<ExternalAgentLifecycleEvent>,
}

impl std::fmt::Debug for ExternalAgentLifecycleManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalAgentLifecycleManager")
            .field("managed_root", &self.managed_root)
            .field("registry_url", &self.registry_url)
            .finish_non_exhaustive()
    }
}

impl ExternalAgentLifecycleManager {
    /// Creates a lifecycle manager rooted at `managed_root` (e.g. `<data_dir>/agents`).
    #[must_use]
    pub fn new(managed_root: PathBuf) -> Self {
        let (events, _) = broadcast::channel(EVENT_BUS_CAPACITY);
        Self {
            managed_root,
            registry_url: crate::acp::install::ACP_REGISTRY_URL.to_owned(),
            npm_override: None,
            npm_cache: Mutex::new(None),
            min_free_bytes: installer::default_min_free_bytes(),
            login_ptys: auth_runner::new_login_pty_manager(),
            slots: Mutex::new(HashMap::new()),
            events,
        }
    }

    /// Overrides the ACP Registry index URL (useful for offline tests or mirrors).
    #[must_use]
    pub fn with_registry_url(mut self, registry_url: String) -> Self {
        self.registry_url = registry_url;
        self
    }

    /// Overrides the `npm` executable path (useful for offline tests).
    #[must_use]
    pub fn with_npm_binary(mut self, npm: Option<PathBuf>) -> Self {
        self.npm_override = npm;
        *self
            .npm_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self
    }

    /// Overrides the minimum free-space check before installation.
    #[must_use]
    pub fn with_min_free_bytes(mut self, bytes: u64) -> Self {
        self.min_free_bytes = bytes;
        self
    }

    /// Subscribes to install, auth-flow, profile, and usage change events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ExternalAgentLifecycleEvent> {
        self.events.subscribe()
    }

    fn slot(&self, agent_id: &str) -> Arc<Mutex<AgentRuntimeSlot>> {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(agent_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(AgentRuntimeSlot::default())))
            .clone()
    }

    fn cached_npm_available(&self) -> bool {
        if let Some(ref bin) = self.npm_override {
            return bin.is_file();
        }
        let mut cache = self
            .npm_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, ref found)) = *cache
            && at.elapsed() < NPM_PROBE_TTL
        {
            return found.is_some();
        }
        let found = installer::resolve_npm_binary(None);
        let ok = found.is_some();
        *cache = Some((Instant::now(), found));
        ok
    }

    fn cached_active_managed(&self, agent_id: &str) -> Option<installer::ManagedBinaryInfo> {
        let slot = self.slot(agent_id);
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &guard.active_managed {
            CachedManaged::Present(info) => return Some(info.clone()),
            CachedManaged::Absent => return None,
            CachedManaged::Unknown => {}
        }
        let loaded = installer::read_active_managed(&self.managed_root, agent_id);
        guard.active_managed = match loaded {
            Some(ref info) => CachedManaged::Present(info.clone()),
            None => CachedManaged::Absent,
        };
        loaded
    }

    fn cached_profile_store(&self, agent_id: &str) -> profiles::ProfileStore {
        let slot = self.slot(agent_id);
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ref store) = guard.profile_store {
            return store.clone();
        }
        let loaded = profiles::load_store(&self.managed_root, agent_id);
        guard.profile_store = Some(loaded.clone());
        loaded
    }

    fn invalidate_install_cache(&self, agent_id: &str) {
        let slot = self.slot(agent_id);
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_managed = CachedManaged::Unknown;
        guard.generation = guard.generation.wrapping_add(1);
    }

    pub(super) fn invalidate_profile_cache(&self, agent_id: &str) {
        let slot = self.slot(agent_id);
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.profile_store = None;
        guard.generation = guard.generation.wrapping_add(1);
    }

    /// Monotonic generation bumped on install, uninstall, profile switch, or logout
    /// so live drivers cleanly respawn when runtime binary or profile changes.
    #[must_use]
    pub fn runtime_generation(&self, agent_id: &str) -> u64 {
        let slot = self.slot(agent_id);
        let guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.generation
    }

    /// Resolves a managed binary installed by this manager (`(exe_path, version)`).
    #[must_use]
    pub fn resolve_managed_binary(
        &self,
        agent_id: &str,
        binary_names: &[String],
    ) -> Option<(PathBuf, Option<String>)> {
        let info = self.cached_active_managed(agent_id)?;
        let exe_name = info.executable.file_name().and_then(|n| n.to_str())?;
        let matches = binary_names.is_empty()
            || binary_names.iter().any(|name| {
                exe_name == name
                    || exe_name
                        .strip_suffix(".cmd")
                        .or_else(|| exe_name.strip_suffix(".exe"))
                        .or_else(|| exe_name.strip_suffix(".bat"))
                        == Some(name.as_str())
            });
        matches.then_some((info.executable, info.version))
    }

    /// Returns the managed binary's bin directory if installed.
    #[must_use]
    pub fn managed_bin_dir(&self, agent_id: &str) -> Option<PathBuf> {
        self.cached_active_managed(agent_id)
            .map(|info| info.bin_dir)
    }

    /// Returns `true` when Escape Agent manages an active installed runtime for `agent_id`.
    #[must_use]
    pub fn has_managed_install(&self, agent_id: &str) -> bool {
        self.cached_active_managed(agent_id).is_some()
    }

    /// Live or cached disk-backed installation snapshot for `descriptor`.
    #[must_use]
    pub fn install_state(&self, descriptor: &ExternalAgentDescriptor) -> ExternalAgentInstallState {
        let slot = self.slot(&descriptor.id);
        let live = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .install_state
            .clone();
        if let Some(live) = live {
            return live;
        }
        let active = self.cached_active_managed(&descriptor.id);
        let npm_ok = self.cached_npm_available();
        installer::state_from_cached(descriptor, active.as_ref(), npm_ok)
    }

    /// Live sign-in flow snapshot for `agent_id`, if any flow has been started.
    #[must_use]
    pub fn auth_flow_state(&self, agent_id: &str) -> Option<ExternalAgentAuthFlowState> {
        let slot = self.slot(agent_id);
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .auth_state
            .clone()
    }

    /// Lists isolated profiles configured for `agent_id`.
    #[must_use]
    pub fn list_profiles(&self, agent_id: &str) -> Vec<ExternalAgentProfileSummary> {
        overlay::store_summaries(self.cached_profile_store(agent_id))
    }

    /// Active profile identifier for `agent_id`, if any profile exists.
    #[must_use]
    pub fn active_profile_id(&self, agent_id: &str) -> Option<String> {
        overlay::store_active_id(&self.cached_profile_store(agent_id))
    }

    /// Returns `true` when the active isolated profile completed an official CLI login.
    #[must_use]
    pub fn is_active_profile_signed_in(&self, agent_id: &str) -> bool {
        overlay::store_active_signed_in(&self.cached_profile_store(agent_id))
    }

    /// Returns isolated environment overrides for the active profile (when present).
    #[must_use]
    pub fn active_isolated_env(&self, agent_id: &str) -> Vec<(String, String)> {
        let Some(profile_id) = self.active_profile_id(agent_id) else {
            return Vec::new();
        };
        let dir = profiles::profile_home_dir(&self.managed_root, agent_id, &profile_id);
        profiles::isolated_env(&dir).unwrap_or_default()
    }

    /// Adds a new isolated profile and makes it active.
    pub fn add_profile(
        &self,
        descriptor: &ExternalAgentDescriptor,
        label: &str,
    ) -> Result<ExternalAgentProfileSummary> {
        let created = profiles::add_profile(&self.managed_root, &descriptor.id, label)?;
        self.invalidate_profile_cache(&descriptor.id);
        self.emit_profiles(descriptor);
        Ok(created)
    }

    /// Switches the active isolated profile for `descriptor`.
    pub fn select_profile(
        &self,
        descriptor: &ExternalAgentDescriptor,
        profile_id: &str,
    ) -> Result<ExternalAgentProfileSummary> {
        let selected = profiles::select_profile(&self.managed_root, &descriptor.id, profile_id)?;
        self.invalidate_profile_cache(&descriptor.id);
        self.emit_profiles(descriptor);
        Ok(selected)
    }

    /// Removes an isolated profile and its private directory.
    pub fn remove_profile(
        &self,
        descriptor: &ExternalAgentDescriptor,
        profile_id: &str,
    ) -> Result<()> {
        profiles::remove_profile(&self.managed_root, &descriptor.id, profile_id)?;
        self.invalidate_profile_cache(&descriptor.id);
        self.emit_profiles(descriptor);
        Ok(())
    }

    /// Returns the managed root directory (`<data_dir>/agents`).
    #[must_use]
    pub fn managed_root(&self) -> &Path {
        &self.managed_root
    }
}

fn is_install_active(phase: ExternalAgentInstallPhase) -> bool {
    matches!(
        phase,
        ExternalAgentInstallPhase::Checking
            | ExternalAgentInstallPhase::Downloading
            | ExternalAgentInstallPhase::Extracting
            | ExternalAgentInstallPhase::Installing
            | ExternalAgentInstallPhase::Validating
    )
}

fn is_auth_active(status: ExternalAgentAuthFlowStatus) -> bool {
    matches!(
        status,
        ExternalAgentAuthFlowStatus::Starting | ExternalAgentAuthFlowStatus::Pending
    )
}

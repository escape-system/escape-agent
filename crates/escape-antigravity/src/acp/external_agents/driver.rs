//! Common driver trait, session preparation request, and thread-safe hub
//! unifying all external subscription-backed coding agent runtimes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use escape_llm::{Catalog, ModelInfo, ProviderInfo, ResolvedModel};
use escape_tools::key_health::KeyHealthProvider;
use escape_types::{ExternalAgentDescriptor, ExternalAgentStatus};
use futures_util::future::join_all;
use tokio::sync::broadcast;

use super::super::error::Result;
use super::super::manager::{
    AcpManagerEvent, AcpMcpBridgeTarget, AcpPromptOutcome, AcpSessionPolicy, AcpSessionSummary,
    PromptAttachment,
};

/// Input parameters passed to [`ExternalAgentDriver::prepare_chat_session`].
#[derive(Debug, Clone, Default)]
pub struct PrepareExternalSessionRequest {
    /// Workspace directory root for the external agent session.
    pub cwd: PathBuf,
    /// Existing external session id to reuse or reattach, when available.
    pub existing_session_id: Option<String>,
    /// Client-side permission mode (`default`, `auto`, `auto_edit`, `yolo`).
    pub session_mode: Option<String>,
    /// Requested model identifier (with or without `<provider_id>/` prefix).
    pub model_id: String,
    /// Optional thinking/effort variant (`low`, `medium`, `high`, `xhigh`, ...).
    pub variant: Option<String>,
    /// Optional system prompt appendix injected when supported by the runtime.
    pub system_append: Option<String>,
    /// Tool restriction and MCP bridge policy bound to this session.
    pub policy: AcpSessionPolicy,
}

/// Shared contract implemented by every external coding agent runtime driver
/// (`AntigravityDriver`, `GenericAcpDriver`, or future vendor adapters).
#[async_trait]
pub trait ExternalAgentDriver: Send + Sync + std::fmt::Debug {
    /// Stable catalog identifier (matches `descriptor().id`).
    fn id(&self) -> &str;

    /// Catalog provider identifier (matches `descriptor().provider_id`).
    fn provider_id(&self) -> &str;

    /// Declarative descriptor describing binary names, auth methods, and protocol.
    fn descriptor(&self) -> &ExternalAgentDescriptor;

    /// Model-catalog [`ProviderInfo`] metadata for this runtime.
    fn provider_info(&self) -> ProviderInfo;

    /// Known and dynamically discovered [`ModelInfo`] rows for this runtime.
    fn models(&self) -> Vec<ModelInfo>;

    /// Honest availability gate controlling whether this driver appears as connected
    /// in chat model pickers without polluting pickers with unconfigured CLIs.
    fn has_signed_in_profile(&self) -> bool;

    /// Maximum bounded prompt attempts for a single turn (e.g. profile rotation count).
    fn max_turn_attempts(&self) -> usize {
        1
    }

    /// Concise human-readable runtime label for logs, notices, and UI badges.
    fn runtime_label(&self) -> &str;

    /// Optional runtime-specific policy note appended to system prompts.
    fn policy_prompt_notes(&self) -> Option<String> {
        None
    }

    /// Resolves `"<provider_id>/<model>[#variant]"` against `base_catalog` and this driver's models.
    fn resolve_catalog_model(
        &self,
        base_catalog: &Catalog,
        reference: &str,
    ) -> Option<ResolvedModel>;

    /// Builds a synthetic [`ResolvedModel`] when a dynamic model id is not yet in the catalog.
    fn fallback_resolved_model(&self, reference: &str) -> Option<ResolvedModel>;

    /// Optional multi-profile health snapshot surfaced to `key_health` (never includes secrets).
    fn pool_health(&self, _now_ms: i64) -> Option<KeyHealthProvider> {
        None
    }

    /// Returns `true` when an Escape Agent MCP bridge target is currently configured.
    fn mcp_bridge_attached(&self) -> bool;

    /// Sets or clears the Escape Agent MCP bridge target injected into new sessions.
    fn set_mcp_bridge(&self, target: Option<AcpMcpBridgeTarget>);

    /// Subscribes to normalized session, permission, question, and turn lifecycle events.
    fn subscribe(&self) -> broadcast::Receiver<AcpManagerEvent>;

    /// Re-emits parked permission/question snapshots (optionally scoped to `session_id`).
    async fn reemit_pending(&self, session_id: Option<&str>) -> usize;

    /// Returns an honest live availability snapshot without scraping third-party tokens.
    async fn status(&self) -> ExternalAgentStatus;

    /// Lists sessions known to the runtime (optionally filtered to `cwd`).
    async fn list_sessions(&self, cwd: Option<&Path>) -> Result<Vec<AcpSessionSummary>>;

    /// Opens a fresh session bound to `cwd` and `policy`.
    async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary>;

    /// Ensures a usable session matching `req`, applying requested model and variant options.
    ///
    /// Returns `(summary, created_fresh)`.
    async fn prepare_chat_session(
        &self,
        req: &PrepareExternalSessionRequest,
    ) -> Result<(AcpSessionSummary, bool)>;

    /// Executes one prompt turn on `session_id`.
    async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[PromptAttachment],
    ) -> Result<AcpPromptOutcome>;

    /// Requests cooperative cancellation of the active prompt on `session_id`.
    async fn cancel_prompt(&self, session_id: &str) -> Result<()>;

    /// Closes `session_id` on the runtime (when supported) and removes local state.
    async fn close_session(&self, session_id: &str) -> Result<()>;

    /// Updates a live session configuration option (`model`, `thought_level`, ...).
    async fn set_session_config(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary>;

    /// Updates the client-side permission policy mode (`default`, `auto`, `auto_edit`, `yolo`).
    async fn set_session_mode(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary>;

    /// Replies to a pending permission approval prompt (`None` cancels).
    async fn reply_permission(&self, request_id: &str, option_id: Option<&str>) -> Result<()>;

    /// Replies to a pending interactive question prompt (`None` cancels).
    async fn reply_question(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()>;

    /// Optional live quota/rate-limit refresh for runtimes that expose an official endpoint.
    async fn refresh_usage(&self) -> Result<escape_types::ExternalAgentUsageSnapshot> {
        Err(crate::acp::error::AcpError::Unsupported("usage reporting"))
    }

    /// Cleanly terminates active sessions and underlying runtime child processes.
    async fn shutdown(&self);
}

/// Thread-safe registry of live [`ExternalAgentDriver`] instances shared across
/// server routes, catalog resolution, MCP bridge wiring, and turn hooks.
#[derive(Clone, Default)]
pub struct ExternalAgentHub {
    drivers: Arc<RwLock<Vec<Arc<dyn ExternalAgentDriver>>>>,
    lifecycle: Arc<RwLock<Option<Arc<super::lifecycle::ExternalAgentLifecycleManager>>>>,
}

impl std::fmt::Debug for ExternalAgentHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ids: Vec<String> = self.all().into_iter().map(|d| d.id().to_owned()).collect();
        f.debug_struct("ExternalAgentHub")
            .field("drivers", &ids)
            .finish()
    }
}

impl ExternalAgentHub {
    /// Creates an empty hub.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `driver`, replacing any existing driver with the same `id` or `provider_id`.
    pub fn register(&self, driver: Arc<dyn ExternalAgentDriver>) {
        let id = driver.id().to_owned();
        let provider_id = driver.provider_id().to_owned();
        let mut guard = self
            .drivers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|existing| {
            existing.id() != id
                && existing.provider_id() != id
                && existing.id() != provider_id
                && existing.provider_id() != provider_id
        });
        guard.push(driver);
    }

    /// Looks up a driver by either its `id` or `provider_id`.
    #[must_use]
    pub fn get(&self, id_or_provider: &str) -> Option<Arc<dyn ExternalAgentDriver>> {
        let guard = self
            .drivers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .find(|driver| driver.id() == id_or_provider || driver.provider_id() == id_or_provider)
            .cloned()
    }

    /// Returns a snapshot of all registered drivers in registration order.
    #[must_use]
    pub fn all(&self) -> Vec<Arc<dyn ExternalAgentDriver>> {
        self.drivers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Attaches the shared managed lifecycle manager (install, profiles, official CLI login).
    pub fn set_lifecycle(&self, lifecycle: Arc<super::lifecycle::ExternalAgentLifecycleManager>) {
        *self
            .lifecycle
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(lifecycle);
    }

    /// Returns the attached managed lifecycle manager, if configured.
    #[must_use]
    pub fn lifecycle(&self) -> Option<Arc<super::lifecycle::ExternalAgentLifecycleManager>> {
        self.lifecycle
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Enriches `status` with cached lifecycle state when a manager is attached.
    pub fn enrich_status(&self, status: &mut ExternalAgentStatus) {
        if status.descriptor.id == escape_types::ANTIGRAVITY_ACP_PROVIDER_ID {
            return;
        }
        let Some(lc) = self.lifecycle() else {
            return;
        };
        let authoritative = (status.descriptor.protocol
            == escape_types::ExternalAgentProtocol::CodexAppServer)
            .then_some(status.signed_in);
        lc.apply_status_overlay(status, authoritative);
    }

    /// Concurrently probes live availability for every registered driver.
    pub async fn discover_all(&self) -> Vec<ExternalAgentStatus> {
        let drivers = self.all();
        let futures = drivers.iter().map(|driver| async move {
            let mut status = driver.status().await;
            self.enrich_status(&mut status);
            status
        });
        join_all(futures).await
    }

    /// Propagates the MCP bridge target (or clears it when `None`) across all registered drivers.
    pub fn set_mcp_bridge_all(&self, target: Option<&AcpMcpBridgeTarget>) {
        for driver in self.all() {
            driver.set_mcp_bridge(target.cloned());
        }
    }

    /// Cleanly shuts down all registered drivers concurrently.
    pub async fn shutdown_all(&self) {
        let drivers = self.all();
        let futures = drivers.iter().map(|driver| driver.shutdown());
        join_all(futures).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::external_agents::generic_acp::{GenericAcpConfig, GenericAcpDriver};
    use escape_types::{
        ExternalAgentAvailability, ExternalAgentDescriptor, ExternalAgentKind,
        ExternalAgentProtocol,
    };

    fn test_descriptor(id: &str, provider_id: &str, binary: &str) -> ExternalAgentDescriptor {
        ExternalAgentDescriptor {
            id: id.to_owned(),
            provider_id: provider_id.to_owned(),
            display_name: format!("Test {id}"),
            vendor: "TestVendor".to_owned(),
            kind: ExternalAgentKind::Custom,
            protocol: ExternalAgentProtocol::AcpV1,
            description: "Test ACP driver".to_owned(),
            binary_names: vec![binary.to_owned()],
            default_args: Vec::new(),
            registry_id: None,
            min_version: None,
            recommended_version: None,
            install_hint: Some("Install test binary".to_owned()),
            install_command: None,
            install_strategy: None,
            npm_package: None,
            companion_npm_packages: Vec::new(),
            github_release_repo: None,
            icon_id: None,
            login_binary: None,
            login_args: Vec::new(),
            device_code_args: Vec::new(),
            supports_device_code: false,
            login_command: None,
            docs_url: None,
            supports_profiles: false,
            tos_safe: true,
            control_plane_route: format!("/api/agents/{id}"),
            subscription_plans: Vec::new(),
            auth_methods: Vec::new(),
        }
    }

    #[tokio::test]
    async fn hub_registers_replaces_looks_up_discovers_and_sets_bridge() {
        let hub = ExternalAgentHub::new();
        let first: Arc<dyn ExternalAgentDriver> = Arc::new(GenericAcpDriver::new(
            test_descriptor("alpha", "alpha-provider", "escape_missing_alpha_xyz"),
            GenericAcpConfig::default(),
        ));
        let second: Arc<dyn ExternalAgentDriver> = Arc::new(GenericAcpDriver::new(
            test_descriptor("beta", "beta-provider", "escape_missing_beta_xyz"),
            GenericAcpConfig::default(),
        ));
        hub.register(Arc::clone(&first));
        hub.register(Arc::clone(&second));
        assert_eq!(hub.all().len(), 2);
        assert_eq!(hub.get("alpha").expect("by id").id(), "alpha");
        assert_eq!(
            hub.get("alpha-provider").expect("by provider").id(),
            "alpha"
        );
        assert!(hub.get("unknown").is_none());

        // Replace driver sharing provider_id "alpha-provider".
        let replacement: Arc<dyn ExternalAgentDriver> = Arc::new(GenericAcpDriver::new(
            test_descriptor("alpha-v2", "alpha-provider", "escape_missing_alpha_v2_xyz"),
            GenericAcpConfig::default(),
        ));
        hub.register(Arc::clone(&replacement));
        assert_eq!(hub.all().len(), 2);
        assert!(hub.get("alpha").is_none());
        assert_eq!(
            hub.get("alpha-provider").expect("replaced").id(),
            "alpha-v2"
        );
        assert_eq!(
            hub.get("alpha-v2").expect("new id").provider_id(),
            "alpha-provider"
        );

        // Bridge propagation and clearing.
        let bridge = AcpMcpBridgeTarget {
            server_url: Some("http://127.0.0.1:4321".to_owned()),
            ..AcpMcpBridgeTarget::default()
        };
        hub.set_mcp_bridge_all(Some(&bridge));
        assert!(hub.all().iter().all(|d| d.mcp_bridge_attached()));
        hub.set_mcp_bridge_all(None);
        assert!(hub.all().iter().all(|d| !d.mcp_bridge_attached()));

        // Concurrent discovery reports honest NotInstalled status.
        let statuses = hub.discover_all().await;
        assert_eq!(statuses.len(), 2);
        assert!(
            statuses
                .iter()
                .all(|s| s.availability == ExternalAgentAvailability::NotInstalled && !s.signed_in)
        );
    }
}

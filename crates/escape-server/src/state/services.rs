use std::sync::Arc;

use escape_antigravity::AntigravityService;
use escape_antigravity::acp::AntigravityAcpManager;
use escape_jobs::JobService;
use escape_llm::SharedLlmClient;
use escape_lsp::LspSupervisor;
use escape_observer::ObserverEngine;
use escape_plugin::PluginRegistry;
use escape_pty::PtyManager;
use escape_runtime::AutomationService;

use crate::data::mcp::McpManager;
use crate::permission::PermissionBroker;

use super::AppState;

impl AppState {
    /// Attach the observer engine used by the experimental audit routes.
    ///
    /// CLI wiring: `state.with_observer_engine(Arc::clone(&handle.engine))`
    /// where `handle` is the [`crate::observer_host::ObserverHandle`].
    #[must_use]
    pub fn with_observer_engine(mut self, observer: Arc<ObserverEngine>) -> Self {
        self.observer = Some(observer);
        self
    }

    #[must_use]
    pub fn observer(&self) -> Option<&Arc<ObserverEngine>> {
        self.observer.as_ref()
    }

    /// Attach the self-update controller serving `/api/update/*`.
    #[must_use]
    pub fn with_update_controller(
        mut self,
        controller: Arc<dyn crate::data::update::UpdateController>,
    ) -> Self {
        self.update_controller = Some(controller);
        self
    }

    #[must_use]
    pub fn update_controller(&self) -> Option<Arc<dyn crate::data::update::UpdateController>> {
        self.update_controller.clone()
    }

    /// Attach the broker the runtime uses to resolve `ask` permissions.
    #[must_use]
    pub fn with_permissions(mut self, broker: Arc<PermissionBroker>) -> Self {
        self.permissions = Some(broker);
        self
    }

    #[must_use]
    pub fn permissions(&self) -> Option<&Arc<PermissionBroker>> {
        self.permissions.as_ref()
    }

    /// Attach the in-process PTY manager serving `/api/pty`.
    #[must_use]
    pub fn with_pty(mut self, pty: Arc<PtyManager>) -> Self {
        self.pty = Some(pty);
        self
    }

    #[must_use]
    pub fn pty(&self) -> Option<&Arc<PtyManager>> {
        self.pty.as_ref()
    }

    /// Attach the MCP manager serving `/api/mcp`.
    ///
    /// CLI wiring:
    /// `state.with_mcp(Arc::new(McpManager::from_config(services.config.as_ref(), &directory)?))`.
    /// Nothing connects until `POST /api/experimental/mcp/:server/connect`.
    #[must_use]
    pub fn with_mcp(mut self, manager: Arc<McpManager>) -> Self {
        self.mcp = Some(manager);
        self
    }

    #[must_use]
    pub fn mcp(&self) -> Option<&Arc<McpManager>> {
        self.mcp.as_ref()
    }

    /// Attach the LSP supervisor serving `/api/lsp`.
    ///
    /// CLI wiring:
    /// `state.with_lsp(Arc::new(LspSupervisor::new(LspConfig::from_config(services.config.merged()), directory.clone())))`,
    /// or `LspSupervisor::with_options(...)` for custom tuning. Servers spawn
    /// lazily on file use; the status route never forces a spawn.
    ///
    /// The supervisor's event stream is bridged onto the SSE bus here. The task
    /// holds only the broadcast receiver, so it ends when the last supervisor
    /// handle is dropped.
    #[must_use]
    pub fn with_lsp(mut self, supervisor: Arc<LspSupervisor>) -> Self {
        crate::data::lsp::bridge_events(&supervisor, &self.bus);
        self.lsp = Some(supervisor);
        self
    }

    #[must_use]
    pub fn lsp(&self) -> Option<&Arc<LspSupervisor>> {
        self.lsp.as_ref()
    }

    /// Attach the native plugin registry serving `/api/plugin`.
    ///
    /// CLI wiring: register built-ins on `PluginRegistry::new()` first, then
    /// `state.with_plugins(Arc::new(registry))`. The JS sidecar is not started
    /// by the server.
    #[must_use]
    pub fn with_plugins(mut self, registry: Arc<PluginRegistry>) -> Self {
        self.plugins = Some(registry);
        self
    }

    #[must_use]
    pub fn plugins(&self) -> Option<&Arc<PluginRegistry>> {
        self.plugins.as_ref()
    }

    /// Attach the conveyor job service serving `/api/job/*`,
    /// `/api/experimental/lane*`, and the conveyor-aware shell tool.
    #[must_use]
    pub fn with_jobs(mut self, jobs: Arc<JobService>) -> Self {
        self.jobs = Some(jobs);
        self
    }

    #[must_use]
    pub fn jobs(&self) -> Option<&Arc<JobService>> {
        self.jobs.as_ref()
    }

    /// Attach the automation service serving `/api/experimental/automation*`.
    #[must_use]
    pub fn with_automations(self, service: Arc<AutomationService>) -> Self {
        self.set_automations(service);
        self
    }

    /// Set or replace the automation service after construction.
    ///
    /// Shared across clones of this [`AppState`].
    pub fn set_automations(&self, service: Arc<AutomationService>) {
        *self
            .automations
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(service);
    }

    /// Return the attached automation service, if any.
    #[must_use]
    pub fn automations(&self) -> Option<Arc<AutomationService>> {
        self.automations
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Compat alias for [`Self::with_jobs`].
    #[must_use]
    pub fn with_lanes(self, jobs: Arc<JobService>) -> Self {
        self.with_jobs(jobs)
    }

    /// Compat alias for [`Self::jobs`].
    #[must_use]
    pub fn lanes(&self) -> Option<&Arc<JobService>> {
        self.jobs()
    }

    /// Attach the native Google Antigravity OAuth, account pool, and quota service.
    #[must_use]
    pub fn with_antigravity(mut self, antigravity: Arc<AntigravityService>) -> Self {
        self.antigravity = Some(antigravity);
        self
    }

    #[must_use]
    pub fn antigravity(&self) -> Option<&Arc<AntigravityService>> {
        self.antigravity.as_ref()
    }

    /// Attach the ToS-safe Antigravity ACP control-plane manager (`agy acp`).
    /// Also registers it inside [`Self::external_agents`] so unified routes and
    /// turn hooks see Antigravity alongside every other runtime agent.
    #[must_use]
    pub fn with_antigravity_acp(mut self, antigravity_acp: Arc<AntigravityAcpManager>) -> Self {
        self.external_agents
            .register(Arc::new(escape_antigravity::acp::AntigravityDriver::new(
                Arc::clone(&antigravity_acp),
            )));
        self.antigravity_acp = Some(antigravity_acp);
        self
    }

    #[must_use]
    pub fn antigravity_acp(&self) -> Option<&Arc<AntigravityAcpManager>> {
        self.antigravity_acp.as_ref()
    }

    /// Replace the unified external-agent runtime hub.
    #[must_use]
    pub fn with_external_agents(
        mut self,
        external_agents: Arc<escape_antigravity::acp::ExternalAgentHub>,
    ) -> Self {
        self.external_agents = external_agents;
        self
    }

    /// Access the unified hub holding every registered external runtime agent driver.
    #[must_use]
    pub fn external_agents(&self) -> &Arc<escape_antigravity::acp::ExternalAgentHub> {
        &self.external_agents
    }

    /// Attach the shared LLM client so HTTP rate-limit headers and connection pools
    /// can be queried by control-plane routes.
    #[must_use]
    pub fn with_llm(mut self, llm: Arc<SharedLlmClient>) -> Self {
        self.llm = Some(llm);
        self
    }

    #[must_use]
    pub fn llm(&self) -> Option<&Arc<SharedLlmClient>> {
        self.llm.as_ref()
    }
}

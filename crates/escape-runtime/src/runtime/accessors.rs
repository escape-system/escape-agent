use std::sync::Arc;

use escape_tools::code_map::SemanticPrecisionOracle;
use escape_types::SessionInfo;

use super::{
    EditDiagnosticsHook, HarnessTurnHook, PluginHookSink, Runtime, ScribeModel, ToolProvider,
};

impl Runtime {
    /// Attach the host-supplied scribe model used by the `digest` tool.
    #[must_use]
    pub fn with_scribe(self, scribe: Arc<dyn ScribeModel>) -> Self {
        *self.inner.scribe.lock().expect("scribe slot") = Some(scribe);
        self
    }

    pub(crate) fn scribe_model(&self) -> Option<Arc<dyn ScribeModel>> {
        self.inner.scribe.lock().expect("scribe slot").clone()
    }

    /// Recent model-level provider failures recorded by the turn fallback.
    ///
    /// The spawn chooser removes unhealthy references from its candidate list
    /// (as `Denied` skips) and the registry reports them; the table lives on
    /// the runtime so every session of one process shares it, and it needs no
    /// `RuntimeConfig` field (`docs/05-subagents.md`).
    #[must_use]
    pub fn model_health(&self) -> &Arc<escape_llm::ModelHealth> {
        &self.inner.model_health
    }

    /// Per-credential rotation state ([`escape_llm::KeyPool`]).
    ///
    /// One table per process, shared by every session: a key that ran out of
    /// quota for one turn is out of rotation for the next one too (until its
    /// cooldown expires). The turn loop consults it through
    /// [`Runtime::credential_pool`](crate::turn) and marks failures there; the
    /// spawn report and the quota surface read [`escape_llm::KeyPool::entries`].
    #[must_use]
    pub fn key_pool(&self) -> &Arc<escape_llm::KeyPool> {
        &self.inner.key_pool
    }

    /// Attach a host tool provider (MCP, LSP, plugins, …). Providers are
    /// merged after [`RuntimeConfig::tools`] and before the runtime's own tool
    /// sets on every execution.
    pub fn add_tool_provider(&self, provider: Arc<dyn ToolProvider>) {
        self.inner
            .tool_providers
            .lock()
            .expect("tool providers")
            .push(provider);
    }

    /// Tools returned by every attached provider for this session/agent.
    pub(crate) fn provider_tools(
        &self,
        session: &SessionInfo,
        agent: &str,
    ) -> Vec<Arc<dyn escape_tools::Tool>> {
        let providers: Vec<Arc<dyn ToolProvider>> = self
            .inner
            .tool_providers
            .lock()
            .expect("tool providers")
            .clone();
        providers
            .iter()
            .flat_map(|provider| provider.tools(session, agent))
            .collect()
    }

    /// Attach the job conveyor scheduler (`job` and conveyor-aware `shell`).
    #[must_use]
    pub fn with_jobs(self, jobs: Arc<escape_jobs::JobService>) -> Self {
        *self.inner.jobs.lock().expect("jobs slot") = Some(jobs);
        self
    }

    /// Compat alias for [`Self::with_jobs`].
    #[must_use]
    pub fn with_lanes(self, jobs: Arc<escape_jobs::JobService>) -> Self {
        self.with_jobs(jobs)
    }

    /// Attach a host post-edit LSP diagnostics hook.
    #[must_use]
    pub fn with_edit_diagnostics(self, hook: Arc<dyn EditDiagnosticsHook>) -> Self {
        *self
            .inner
            .edit_diagnostics
            .lock()
            .expect("edit diagnostics slot") = Some(hook);
        self
    }

    /// Set or replace the post-edit LSP diagnostics hook after construction.
    pub fn set_edit_diagnostics_hook(&self, hook: Arc<dyn EditDiagnosticsHook>) {
        *self
            .inner
            .edit_diagnostics
            .lock()
            .expect("edit diagnostics slot") = Some(hook);
    }

    /// The attached post-edit LSP diagnostics hook, if any.
    #[must_use]
    pub fn edit_diagnostics(&self) -> Option<Arc<dyn EditDiagnosticsHook>> {
        self.inner
            .edit_diagnostics
            .lock()
            .expect("edit diagnostics slot")
            .clone()
    }

    /// Attach a plugin lifecycle hook sink (`PreToolUse`, `PostToolUse`, `Stop`).
    #[must_use]
    pub fn with_plugin_hooks(self, hooks: Arc<dyn PluginHookSink>) -> Self {
        *self.inner.plugin_hooks.lock().expect("plugin hooks slot") = Some(hooks);
        self
    }

    /// Set or replace the plugin lifecycle hook sink after construction.
    pub fn set_plugin_hooks(&self, hooks: Arc<dyn PluginHookSink>) {
        *self.inner.plugin_hooks.lock().expect("plugin hooks slot") = Some(hooks);
    }

    /// The attached plugin lifecycle hook sink, if any.
    #[must_use]
    pub fn plugin_hooks(&self) -> Option<Arc<dyn PluginHookSink>> {
        self.inner
            .plugin_hooks
            .lock()
            .expect("plugin hooks slot")
            .clone()
    }

    /// Attach a semantic precision oracle (typically backed by `LspSupervisor`)
    /// forwarded to `code_map` calls asking for `lsp` or `hybrid` precision.
    #[must_use]
    pub fn with_semantic_oracle(self, oracle: Arc<dyn SemanticPrecisionOracle>) -> Self {
        *self
            .inner
            .semantic_oracle
            .lock()
            .expect("semantic oracle slot") = Some(oracle);
        self
    }

    /// Set or replace the semantic precision oracle after construction.
    pub fn set_semantic_oracle(&self, oracle: Arc<dyn SemanticPrecisionOracle>) {
        *self
            .inner
            .semantic_oracle
            .lock()
            .expect("semantic oracle slot") = Some(oracle);
    }

    /// The attached semantic precision oracle, if any.
    #[must_use]
    pub fn semantic_oracle(&self) -> Option<Arc<dyn SemanticPrecisionOracle>> {
        self.inner
            .semantic_oracle
            .lock()
            .expect("semantic oracle slot")
            .clone()
    }

    /// Attach a host external-harness turn runner (e.g. ToS-safe Antigravity ACP),
    /// replacing any previously registered hooks for single-hook compatibility.
    #[must_use]
    pub fn with_harness_turn(self, hook: Arc<dyn HarnessTurnHook>) -> Self {
        self.set_harness_turn_hook(hook);
        self
    }

    /// Set or replace the external-harness turn runner after construction
    /// (single-hook compatibility).
    pub fn set_harness_turn_hook(&self, hook: Arc<dyn HarnessTurnHook>) {
        self.inner.harness_registry.set(hook);
    }

    /// Register an external-harness turn hook alongside any existing hooks so
    /// multiple external agent runtimes can coexist simultaneously.
    pub fn register_harness_turn_hook(&self, hook: Arc<dyn HarnessTurnHook>) {
        self.inner.harness_registry.register(hook);
    }

    /// Returns the registered [`HarnessTurnHook`] that handles `model`, if any.
    #[must_use]
    pub fn harness_turn_hook_for(
        &self,
        model: &escape_llm::ResolvedModel,
    ) -> Option<Arc<dyn HarnessTurnHook>> {
        self.inner.harness_registry.hook_for(model)
    }

    /// Returns the registered [`HarnessTurnHook`] that handles `model`, if any.
    #[must_use]
    pub fn harness_turn_hook_for_ref(
        &self,
        model: &escape_types::ModelRef,
    ) -> Option<Arc<dyn HarnessTurnHook>> {
        self.inner.harness_registry.hook_for_ref(model)
    }

    /// Returns a snapshot of all registered external-harness turn hooks.
    #[must_use]
    pub fn harness_turn_hooks(&self) -> Vec<Arc<dyn HarnessTurnHook>> {
        self.inner.harness_registry.all()
    }

    /// Returns `true` when `session_id` is currently executing inside an active harness turn.
    pub(crate) fn is_harness_session_active(&self, session_id: &str) -> bool {
        self.inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .contains(session_id)
    }

    /// Returns `true` when `model` is delegated through any registered [`HarnessTurnHook`].
    pub(crate) fn model_uses_harness(&self, model: &escape_types::ModelRef) -> bool {
        self.inner.harness_registry.handles(model)
    }

    /// The first registered external-harness turn runner, if any (single-hook compatibility).
    #[must_use]
    pub fn harness_turn(&self) -> Option<Arc<dyn HarnessTurnHook>> {
        self.inner.harness_registry.first()
    }

    /// The attached job conveyor service, when the host configured one.
    #[must_use]
    pub fn jobs(&self) -> Option<Arc<escape_jobs::JobService>> {
        self.inner.jobs.lock().expect("jobs slot").clone()
    }

    /// Compat alias for [`Self::jobs`].
    #[must_use]
    pub fn lanes(&self) -> Option<Arc<escape_jobs::JobService>> {
        self.jobs()
    }

    /// Attach the durable automation scheduler service (`automation_*` tools).
    #[must_use]
    pub fn with_automations(self, automations: Arc<crate::automation::AutomationService>) -> Self {
        self.set_automations(automations);
        self
    }

    /// Set or replace the durable automation scheduler service after construction.
    pub fn set_automations(&self, automations: Arc<crate::automation::AutomationService>) {
        *self.inner.automations.lock().expect("automations slot") = Some(automations);
    }

    /// The attached durable automation service, when the host configured one.
    #[must_use]
    pub fn automations(&self) -> Option<Arc<crate::automation::AutomationService>> {
        self.inner
            .automations
            .lock()
            .expect("automations slot")
            .clone()
    }
}

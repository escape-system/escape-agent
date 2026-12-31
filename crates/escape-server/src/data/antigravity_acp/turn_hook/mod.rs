//! Thin wrapper delegating `"antigravity-acp"` chat turns to the unified
//! [`UnifiedHarnessTurnHook`](crate::data::external_agents::UnifiedHarnessTurnHook).

use std::sync::Arc;

use escape_antigravity::acp::{AntigravityAcpManager, AntigravityDriver};
use escape_llm::{Catalog, ResolvedModel};
use escape_runtime::{
    HarnessCancelToken, HarnessPolicyNoteContext, HarnessStreamEvent, HarnessTurnHook,
    HarnessTurnOutcome, HarnessTurnRequest,
};
use escape_types::ModelRef;
use tokio::sync::mpsc;

use crate::data::external_agents::UnifiedHarnessTurnHook;

/// Adapts [`AntigravityAcpManager`] through the unified external-agent harness hook.
#[derive(Debug, Clone)]
pub struct AntigravityAcpTurnHook {
    inner: UnifiedHarnessTurnHook,
}

impl AntigravityAcpTurnHook {
    /// Creates a new chat turn bridge backed by `acp`.
    #[must_use]
    pub fn new(acp: Arc<AntigravityAcpManager>) -> Self {
        Self {
            inner: UnifiedHarnessTurnHook::new(Arc::new(AntigravityDriver::new(acp))),
        }
    }
}

#[async_trait::async_trait]
impl HarnessTurnHook for AntigravityAcpTurnHook {
    fn handles(&self, model: &ModelRef) -> bool {
        self.inner.handles(model)
    }

    fn runtime_label(&self) -> &str {
        self.inner.runtime_label()
    }

    fn policy_prompt_notes(&self, context: &HarnessPolicyNoteContext<'_>) -> Option<String> {
        self.inner.policy_prompt_notes(context)
    }

    fn resolve_model(&self, catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
        self.inner.resolve_model(catalog, reference)
    }

    fn dynamic_models(&self) -> Vec<escape_llm::ModelInfo> {
        self.inner.dynamic_models()
    }

    fn pool_health(&self, now_ms: i64) -> Vec<escape_tools::key_health::KeyHealthProvider> {
        self.inner.pool_health(now_ms)
    }

    async fn run_turn(
        &self,
        request: HarnessTurnRequest,
        cancel: HarnessCancelToken,
        events: mpsc::UnboundedSender<HarnessStreamEvent>,
    ) -> HarnessTurnOutcome {
        self.inner.run_turn(request, cancel, events).await
    }
}

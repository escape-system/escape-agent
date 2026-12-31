//! Session actor, event sink and public runtime surface.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use escape_tools::code_map::SemanticPrecisionOracle;
use tokio::sync::Notify;

mod accessors;
mod actor;
mod checkpoint;
mod construct;
mod events;
mod guards;
mod harness;
mod interrupt;
mod lifecycle;
pub(crate) mod liveness;
pub(crate) mod reliability;
mod state;
mod traits;
pub mod update_resume;
pub(crate) mod waits;

pub(crate) use actor::{ActorHandle, CancelToken, TerminalState};
pub use checkpoint::CheckpointInfo;
pub use harness::HarnessRegistry;
pub use reliability::{PendingRetryView, TreeRuntimeSnapshot};
pub use traits::{
    EditDiagnosticsHook, EventSink, HarnessAttachment, HarnessCancelToken,
    HarnessPolicyNoteContext, HarnessStreamEvent, HarnessToolStatus, HarnessTurnHook,
    HarnessTurnOutcome, HarnessTurnRequest, LlmClientAdapter, MAX_STOP_HOOK_BLOCKS, ModelClient,
    PermissionAsk, PermissionDecision, PermissionHandler, PluginHookSink, PostEditDiagnostics,
    RuntimeConfig, RuntimeError, ScribeError, ScribeFuture, ScribeModel, StopHookDecision,
    ToolHookDecision, ToolHookEvent, ToolHookOutcome, ToolProvider,
};
pub(crate) use waits::WaitHandle;

/// Runtime handle. Cloning is cheap and shares the actor map.
#[derive(Clone)]
pub struct Runtime {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("sessions", &self.active())
            .finish_non_exhaustive()
    }
}

pub(crate) struct ToolCancelEntry {
    pub(crate) call_id: String,
    pub(crate) session_id: String,
    pub(crate) tool: String,
    pub(crate) token: tokio_util::sync::CancellationToken,
}

pub(crate) struct ToolCancelGuard {
    runtime: Runtime,
    call_id: String,
}

impl Drop for ToolCancelGuard {
    fn drop(&mut self) {
        self.runtime
            .inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .remove(&self.call_id);
    }
}

pub(crate) struct PermissionWaitGuard {
    runtime: Runtime,
    session_id: String,
}

impl Drop for PermissionWaitGuard {
    fn drop(&mut self) {
        let mut map = self
            .runtime
            .inner
            .pending_permissions
            .lock()
            .expect("pending permissions");
        if let Some(count) = map.get_mut(&self.session_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.session_id);
            }
        }
    }
}

pub(crate) struct Inner {
    pub(crate) config: RuntimeConfig,
    pub(crate) model: Arc<dyn ModelClient>,
    pub(crate) actors: Mutex<HashMap<String, Arc<ActorHandle>>>,
    pub(crate) observer: Mutex<Option<Arc<crate::observer::ObserverHost>>>,
    pub(crate) scribe: Mutex<Option<Arc<dyn ScribeModel>>>,
    pub(crate) tool_providers: Mutex<Vec<Arc<dyn ToolProvider>>>,
    pub(crate) edit_diagnostics: Mutex<Option<Arc<dyn EditDiagnosticsHook>>>,
    pub(crate) plugin_hooks: Mutex<Option<Arc<dyn PluginHookSink>>>,
    pub(crate) semantic_oracle: Mutex<Option<Arc<dyn SemanticPrecisionOracle>>>,
    pub(crate) harness_registry: HarnessRegistry,
    pub(crate) active_harness_sessions: Mutex<std::collections::HashSet<String>>,
    pub(crate) pending_questions: Mutex<HashMap<String, std::collections::HashSet<String>>>,
    pub(crate) jobs: Mutex<Option<Arc<escape_jobs::JobService>>>,
    pub(crate) automations: Mutex<Option<Arc<crate::automation::AutomationService>>>,
    pub(crate) subagents: Mutex<crate::subagent::SubagentState>,
    /// Recent model-level provider failures, shared by the spawn chooser (skips)
    /// and control-plane reporting (`docs/05-subagents.md`, contract §4). Turn
    /// fallback is disabled; failed turns surface the typed provider error.
    pub(crate) model_health: Arc<escape_llm::ModelHealth>,
    /// Per-credential rotation state: which keys are cooling down for which
    /// provider. The turn loop retries the SAME model on the next key and never
    /// advances `models.chain` (`turn/stream.rs`).
    pub(crate) key_pool: Arc<escape_llm::KeyPool>,
    pub(crate) tool_cancels: Mutex<HashMap<String, ToolCancelEntry>>,
    pub(crate) pending_permissions: Mutex<HashMap<String, usize>>,
    /// Last `observer.advised` enqueue time per session (`observer/advice.rs`).
    pub(crate) observer_advised: Mutex<HashMap<String, i64>>,
    /// Heartbeat throttles, cached session links and repair-ladder bookkeeping.
    pub(crate) liveness: Mutex<liveness::LivenessState>,
    /// Test/self-diagnostic fault injection for checkpoint writes.
    pub(crate) checkpoint_fail: AtomicBool,
    pub(crate) waits: Mutex<waits::WaitManager>,
    pub(crate) reliability: Mutex<reliability::ReliabilityState>,
    pub(crate) shutdown: CancelToken,
    pub(crate) idle: Notify,
    pub(crate) roster_wake: Notify,
    pub(crate) started: AtomicBool,
    pub(crate) update_draining: AtomicBool,
    /// Verification ids with a live async pipeline watcher task.
    pub(crate) verification_watchers: Mutex<std::collections::HashSet<String>>,
}

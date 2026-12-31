use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use super::reliability::ReliabilityState;
use super::{CancelToken, Inner, LlmClientAdapter, ModelClient, Runtime, RuntimeConfig};

impl Runtime {
    /// Production constructor: `config.client` is adapted into a
    /// [`ModelClient`].
    #[must_use]
    pub fn new(config: RuntimeConfig) -> Self {
        let adapter = Arc::new(LlmClientAdapter::new(Arc::clone(&config.client)));
        Self::new_with_model_client(config, adapter)
    }

    /// Constructor for hosts that already own a [`ModelClient`], including
    /// tests with scripted offline models.
    #[must_use]
    pub fn new_with_model_client(config: RuntimeConfig, model: Arc<dyn ModelClient>) -> Self {
        let inner = Arc::new(Inner {
            config,
            model,
            actors: Mutex::new(HashMap::new()),
            observer: Mutex::new(None),
            scribe: Mutex::new(None),
            tool_providers: Mutex::new(Vec::new()),
            edit_diagnostics: Mutex::new(None),
            plugin_hooks: Mutex::new(None),
            semantic_oracle: Mutex::new(None),
            harness_registry: super::HarnessRegistry::new(),
            active_harness_sessions: Mutex::new(std::collections::HashSet::new()),
            pending_questions: Mutex::new(HashMap::new()),
            jobs: Mutex::new(None),
            automations: Mutex::new(None),
            subagents: Mutex::new(crate::subagent::SubagentState::default()),
            model_health: escape_llm::ModelHealth::new(),
            key_pool: escape_llm::KeyPool::new(),
            tool_cancels: Mutex::new(HashMap::new()),
            pending_permissions: Mutex::new(HashMap::new()),
            observer_advised: Mutex::new(HashMap::new()),
            liveness: Mutex::new(super::liveness::LivenessState::default()),
            checkpoint_fail: AtomicBool::new(false),
            waits: Mutex::new(super::waits::WaitManager::default()),
            reliability: Mutex::new(ReliabilityState::default()),
            shutdown: CancelToken::new(),
            idle: Notify::new(),
            roster_wake: Notify::new(),
            started: AtomicBool::new(false),
            update_draining: AtomicBool::new(false),
            verification_watchers: Mutex::new(std::collections::HashSet::new()),
        });
        super::liveness::register_runtime(&inner);
        Self { inner }
    }
}

//! Session actor, event sink and public runtime surface.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oc_tools::code_map::SemanticPrecisionOracle;
use oc_types::payload::EventPayload;
use oc_types::{Durable, EventEnvelope, EventLocation, InterruptReason, SessionId, SessionInfo};
use serde_json::Value;
use tokio::sync::Notify;

mod actor;
mod interrupt;
pub(crate) mod reliability;
mod state;
mod traits;

pub(crate) use actor::{ActorHandle, CancelToken, TerminalState};
pub use reliability::{PendingRetryView, TreeRuntimeSnapshot};
pub use traits::{
    EditDiagnosticsHook, EventSink, HarnessAttachment, HarnessCancelToken, HarnessStreamEvent,
    HarnessToolStatus, HarnessTurnHook, HarnessTurnOutcome, HarnessTurnRequest, LlmClientAdapter,
    ModelClient, PermissionAsk, PermissionDecision, PermissionHandler, PostEditDiagnostics,
    RuntimeConfig, RuntimeError, ScribeError, ScribeFuture, ScribeModel, ToolProvider,
};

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
    pub(crate) semantic_oracle: Mutex<Option<Arc<dyn SemanticPrecisionOracle>>>,
    pub(crate) harness_turn: Mutex<Option<Arc<dyn HarnessTurnHook>>>,
    pub(crate) active_harness_sessions: Mutex<std::collections::HashSet<String>>,
    pub(crate) jobs: Mutex<Option<Arc<oc_jobs::JobService>>>,
    pub(crate) subagents: Mutex<crate::subagent::SubagentState>,
    /// Recent model-level provider failures, shared by the spawn chooser (skips)
    /// and control-plane reporting (`docs/05-subagents.md`, contract §4). Turn
    /// fallback is disabled; failed turns surface the typed provider error.
    pub(crate) model_health: Arc<oc_llm::ModelHealth>,
    /// Per-credential rotation state: which keys are cooling down for which
    /// provider. The turn loop retries the SAME model on the next key and never
    /// advances `models.chain` (`turn/stream.rs`).
    pub(crate) key_pool: Arc<oc_llm::KeyPool>,
    pub(crate) tool_cancels: Mutex<HashMap<String, ToolCancelEntry>>,
    pub(crate) pending_permissions: Mutex<HashMap<String, usize>>,
    /// Last `observer.advised` enqueue time per session (`observer/advice.rs`).
    pub(crate) observer_advised: Mutex<HashMap<String, i64>>,
    pub(crate) reliability: Mutex<reliability::ReliabilityState>,
    pub(crate) shutdown: CancelToken,
    pub(crate) idle: Notify,
    pub(crate) roster_wake: Notify,
    pub(crate) started: AtomicBool,
}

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
        Self {
            inner: Arc::new(Inner {
                config,
                model,
                actors: Mutex::new(HashMap::new()),
                observer: Mutex::new(None),
                scribe: Mutex::new(None),
                tool_providers: Mutex::new(Vec::new()),
                edit_diagnostics: Mutex::new(None),
                semantic_oracle: Mutex::new(None),
                harness_turn: Mutex::new(None),
                active_harness_sessions: Mutex::new(std::collections::HashSet::new()),
                jobs: Mutex::new(None),
                subagents: Mutex::new(crate::subagent::SubagentState::default()),
                model_health: oc_llm::ModelHealth::new(),
                key_pool: oc_llm::KeyPool::new(),
                tool_cancels: Mutex::new(HashMap::new()),
                pending_permissions: Mutex::new(HashMap::new()),
                observer_advised: Mutex::new(HashMap::new()),
                reliability: Mutex::new(reliability::ReliabilityState::default()),
                shutdown: CancelToken::new(),
                idle: Notify::new(),
                roster_wake: Notify::new(),
                started: AtomicBool::new(false),
            }),
        }
    }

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
    pub fn model_health(&self) -> &Arc<oc_llm::ModelHealth> {
        &self.inner.model_health
    }

    /// Per-credential rotation state ([`oc_llm::KeyPool`]).
    ///
    /// One table per process, shared by every session: a key that ran out of
    /// quota for one turn is out of rotation for the next one too (until its
    /// cooldown expires). The turn loop consults it through
    /// [`Runtime::credential_pool`](crate::turn) and marks failures there; the
    /// spawn report and the quota surface read [`oc_llm::KeyPool::entries`].
    #[must_use]
    pub fn key_pool(&self) -> &Arc<oc_llm::KeyPool> {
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
    ) -> Vec<Arc<dyn oc_tools::Tool>> {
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
    pub fn with_jobs(self, jobs: Arc<oc_jobs::JobService>) -> Self {
        *self.inner.jobs.lock().expect("jobs slot") = Some(jobs);
        self
    }

    /// Compat alias for [`Self::with_jobs`].
    #[must_use]
    pub fn with_lanes(self, jobs: Arc<oc_jobs::JobService>) -> Self {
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

    /// Attach a host external-harness turn runner (e.g. ToS-safe Antigravity ACP).
    #[must_use]
    pub fn with_harness_turn(self, hook: Arc<dyn HarnessTurnHook>) -> Self {
        *self.inner.harness_turn.lock().expect("harness turn slot") = Some(hook);
        self
    }

    /// Set or replace the external-harness turn runner after construction.
    pub fn set_harness_turn_hook(&self, hook: Arc<dyn HarnessTurnHook>) {
        *self.inner.harness_turn.lock().expect("harness turn slot") = Some(hook);
    }

    /// Returns `true` when `session_id` is currently executing inside an active harness turn.
    pub(crate) fn is_harness_session_active(&self, session_id: &str) -> bool {
        self.inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .contains(session_id)
    }

    /// Returns `true` when `model` is delegated through the attached [`HarnessTurnHook`].
    pub(crate) fn model_uses_harness(&self, model: &oc_types::ModelRef) -> bool {
        self.harness_turn().is_some_and(|hook| hook.handles(model))
    }

    /// The attached external-harness turn runner, if any.
    #[must_use]
    pub fn harness_turn(&self) -> Option<Arc<dyn HarnessTurnHook>> {
        self.inner
            .harness_turn
            .lock()
            .expect("harness turn slot")
            .clone()
    }

    /// The attached job conveyor service, when the host configured one.
    #[must_use]
    pub fn jobs(&self) -> Option<Arc<oc_jobs::JobService>> {
        self.inner.jobs.lock().expect("jobs slot").clone()
    }

    /// Compat alias for [`Self::jobs`].
    #[must_use]
    pub fn lanes(&self) -> Option<Arc<oc_jobs::JobService>> {
        self.jobs()
    }

    pub(crate) fn register_tool_cancel(
        &self,
        call_id: &str,
        session_id: &str,
        tool: &str,
        token: tokio_util::sync::CancellationToken,
    ) -> ToolCancelGuard {
        self.inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .insert(
                call_id.to_owned(),
                ToolCancelEntry {
                    call_id: call_id.to_owned(),
                    session_id: session_id.to_owned(),
                    tool: tool.to_owned(),
                    token,
                },
            );
        ToolCancelGuard {
            runtime: self.clone(),
            call_id: call_id.to_owned(),
        }
    }

    /// Cancel running tool call(s) matching `target` (either a `tool_call_id`
    /// or a `session_id` with a running non-`subagent` tool call).
    pub(crate) fn cancel_tool_call(&self, target: &str) -> usize {
        let tokens: Vec<tokio_util::sync::CancellationToken> = self
            .inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .values()
            .filter(|entry| {
                entry.tool != "subagent" && (entry.call_id == target || entry.session_id == target)
            })
            .map(|entry| entry.token.clone())
            .collect();
        let count = tokens.len();
        for token in tokens {
            token.cancel();
        }
        count
    }

    pub(crate) fn enter_permission_wait(&self, session_id: &str) -> PermissionWaitGuard {
        *self
            .inner
            .pending_permissions
            .lock()
            .expect("pending permissions")
            .entry(session_id.to_owned())
            .or_insert(0) += 1;
        PermissionWaitGuard {
            runtime: self.clone(),
            session_id: session_id.to_owned(),
        }
    }

    pub(crate) fn is_waiting_permission(&self, session_id: &str) -> bool {
        self.inner
            .pending_permissions
            .lock()
            .expect("pending permissions")
            .get(session_id)
            .copied()
            .unwrap_or(0)
            > 0
    }

    /// Recover stale executions and wake sessions with deliverable inbox rows.
    ///
    /// Claims are process-local, so a fresh runtime already has no claims; the
    /// recovery pass repairs the durable rows a crashed process left behind.
    pub async fn start(&self) -> Result<(), RuntimeError> {
        if self.inner.shutdown.is_cancelled() {
            return Err(RuntimeError::Shutdown);
        }
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let recovered = self.recover().await;
        match recovered {
            Ok(interrupted) => {
                self.start_observer_worker();
                self.schedule_boot_recovery_resumes(interrupted).await;
                Ok(())
            }
            Err(error) => {
                self.inner.started.store(false, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    /// Ensure the session has an actor and wake it. Admission belongs to the
    /// server: it writes the inbox row and user message before calling this.
    pub async fn notify(&self, session_id: &str) -> Result<(), RuntimeError> {
        self.notify_local(session_id).await?;
        self.ensure_observer_ticker(session_id).await;
        Ok(())
    }

    /// Wake a session without starting an observer ticker.
    ///
    /// Observer-driven input uses this so the ticker future does not depend on
    /// itself through `notify`.
    pub(crate) async fn notify_local(&self, session_id: &str) -> Result<(), RuntimeError> {
        if self.inner.shutdown.is_cancelled() {
            return Err(RuntimeError::Shutdown);
        }
        if self
            .inner
            .config
            .store
            .get_session(session_id)
            .await?
            .is_none()
        {
            return Err(RuntimeError::SessionNotFound(session_id.to_owned()));
        }
        self.ensure_actor(session_id);
        Ok(())
    }

    /// Mark the session's current execution as detached from the request.
    ///
    /// Returns `false` when the session has no running execution: there is
    /// nothing to detach, and the caller may still report success. The flag is
    /// consumed by the turn's foreground `subagent` wait (see
    /// [`crate::subagent`]); it never cancels anything.
    pub fn request_background(&self, session_id: &str) -> Result<bool, RuntimeError> {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session_id).cloned()
        };
        let Some(handle) = handle else {
            return Ok(false);
        };
        if !handle.running.load(Ordering::SeqCst) {
            return Ok(false);
        }
        handle.background.store(true, Ordering::SeqCst);
        handle.wake.notify_one();
        self.inner.roster_wake.notify_waiters();
        Ok(true)
    }

    pub(crate) fn is_actor_running(&self, session_id: &str) -> bool {
        let actors = self.inner.actors.lock().expect("actor map");
        actors
            .get(session_id)
            .is_some_and(|handle| handle.running.load(Ordering::SeqCst))
    }

    /// Consume a pending background request for `session`, clearing it so one
    /// request detaches one wait.
    #[allow(dead_code)]
    pub(crate) fn take_background_request(&self, session: &str) -> bool {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        handle.is_some_and(|handle| handle.background.swap(false, Ordering::SeqCst))
    }

    /// Check whether a background detach has been requested for `session`
    /// without clearing it, so parallel foreground waits in the same step can
    /// all observe the request.
    pub(crate) fn has_background_request(&self, session: &str) -> bool {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        handle.is_some_and(|handle| handle.background.load(Ordering::SeqCst))
    }

    /// Clear any pending background request for `session`.
    pub(crate) fn clear_background_request(&self, session: &str) {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        if let Some(handle) = handle {
            handle.background.store(false, Ordering::SeqCst);
        }
    }

    /// Wait until the session actor has no running execution and no deliverable
    /// inbox rows.
    pub async fn wait_idle(&self, session_id: &str, timeout: Duration) -> Result<(), RuntimeError> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_idle(session_id).await? {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(RuntimeError::Timeout(session_id.to_owned()));
            }
            let notified = self.inner.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_idle(session_id).await? {
                return Ok(());
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return Err(RuntimeError::Timeout(session_id.to_owned()));
            }
        }
    }

    /// Sessions with a running execution, sorted for deterministic output.
    #[must_use]
    pub fn active(&self) -> Vec<String> {
        let actors = self.inner.actors.lock().expect("actor map");
        let mut active: Vec<String> = actors
            .iter()
            .filter(|(_, handle)| handle.running.load(Ordering::SeqCst))
            .map(|(session, _)| session.clone())
            .collect();
        active.sort();
        active
    }

    /// Cancel every execution, wait up to five seconds for finalizers, and drop
    /// the actor map. New [`notify`](Self::notify) calls fail afterwards.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel(InterruptReason::Shutdown);
        let handles: Vec<Arc<ActorHandle>> = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.values().cloned().collect()
        };
        for handle in &handles {
            if let Some(token) = handle.cancel.lock().expect("cancel slot").clone() {
                token.cancel(InterruptReason::Shutdown);
            }
            handle.wake.notify_one();
        }
        for handle in handles {
            let join = handle.join.lock().expect("join slot").take();
            if let Some(join) = join {
                let _ = tokio::time::timeout(Duration::from_secs(5), join).await;
            }
        }
        self.inner.actors.lock().expect("actor map").clear();
        self.stop_observer();
    }

    /// Publish one typed event. Durable payloads are appended to the store
    /// first, and the envelope carries the allocated sequence number.
    pub(crate) async fn emit<P: EventPayload>(
        &self,
        session: &str,
        directory: &str,
        payload: P,
    ) -> Result<(), RuntimeError> {
        let data = payload.data();
        let mut envelope = EventEnvelope::now(P::TYPE, data.clone());
        envelope.location = Some(EventLocation {
            directory: directory.to_owned(),
        });
        if P::DURABLE {
            let created = envelope.created.unwrap_or_else(oc_types::now_millis);
            let seq = self
                .inner
                .config
                .store
                .append_event(oc_store::NewEvent {
                    id: envelope.id.as_str().to_owned(),
                    aggregate_id: session.to_owned(),
                    kind: P::TYPE.to_owned(),
                    data,
                    durable: true,
                    version: P::VERSION,
                    created,
                })
                .await?;
            envelope.durable = Some(Durable {
                aggregate_id: session.to_owned(),
                seq,
                version: P::VERSION,
            });
        }
        self.inner.config.sink.publish(envelope);
        if P::TYPE.starts_with("session.") {
            self.inner.roster_wake.notify_waiters();
        }
        Ok(())
    }

    /// Enqueue an inbox item in SQLite and publish its durable
    /// `session.inbox.enqueued` event so live SSE clients see the message
    /// without refreshing.
    pub(crate) async fn enqueue_and_emit(
        &self,
        inbox: oc_store::NewInbox,
    ) -> Result<Value, RuntimeError> {
        let session_id = inbox.session_id.clone();
        let inbox_id = inbox.id.clone();
        let item = self.inner.config.store.enqueue(inbox).await?;
        self.emit_inbox_enqueued(&session_id, &inbox_id, &item)
            .await?;
        Ok(item)
    }

    /// Enqueue a peer inbox item and materialise its transcript row in one
    /// transaction, then publish `session.inbox.enqueued`.
    ///
    /// [`Self::enqueue_and_emit`] leaves the message invisible to every
    /// transcript reader until the runtime promotes it, so a queued-then-
    /// cancelled peer message never becomes history. This entry point commits
    /// the doorbell and the `synthetic` row together (see
    /// [`oc_store::Store::enqueue_materialized`]), so the message is readable
    /// immediately with `metadata.delivered = false` and a cancellation keeps
    /// it with a `metadata.cancelled` marker.
    pub(crate) async fn enqueue_materialized(
        &self,
        inbox: oc_store::NewInbox,
    ) -> Result<(oc_store::InboxRow, oc_types::MessageId), RuntimeError> {
        let session_id = inbox.session_id.clone();
        let inbox_id = inbox.id.clone();
        let (row, message_id) = self.inner.config.store.enqueue_materialized(&inbox).await?;
        let wire = row.to_wire();
        self.emit_inbox_enqueued(&session_id, &inbox_id, &wire)
            .await?;
        Ok((row, message_id))
    }

    async fn emit_inbox_enqueued(
        &self,
        session_id: &str,
        inbox_id: &str,
        item: &Value,
    ) -> Result<(), RuntimeError> {
        let directory = self
            .inner
            .config
            .store
            .get_session(session_id)
            .await?
            .and_then(|value| {
                value
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if let Ok(parsed) = serde_json::from_value::<oc_types::InboxItem>(item.clone()) {
            self.emit(
                session_id,
                &directory,
                oc_types::payload::SessionInboxEnqueued {
                    session_id: SessionId::from_wire(session_id.to_owned()),
                    inbox_id: oc_types::MessageId::from_wire(inbox_id.to_owned()),
                    item: parsed,
                },
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) fn session_id(session: &str) -> SessionId {
        SessionId::from_wire(session.to_owned())
    }
}

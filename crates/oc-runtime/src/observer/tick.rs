use std::sync::Arc;
use std::time::Duration;

use oc_observer::{GoalSnapshot, HostFlag, ObserverAction, ObserverRun, RootContext};

use crate::runtime::{Runtime, RuntimeError};

use super::MIN_TICK_MS;
use super::host::ObserverHost;
use super::strips::build_tree;

impl Runtime {
    /// Start one ticker for the root that owns `session`, if not running.
    pub(crate) async fn ensure_observer_ticker(&self, session: &str) {
        let Some(host) = self.observer_host() else {
            return;
        };
        let root = match self.inner.config.store.session_node(session).await {
            Ok(Some(node)) => node.root_id,
            Ok(None) => session.to_owned(),
            Err(error) => {
                tracing::warn!(session = %session, error = %error, "observer ticker: session node lookup failed");
                session.to_owned()
            }
        };
        let mut tickers = host.tickers.lock().expect("observer tickers");
        if tickers.contains_key(&root) {
            let mut epochs = host.ticker_epochs.lock().expect("observer ticker epochs");
            let entry = epochs.entry(root).or_insert(0);
            *entry = entry.saturating_add(1);
            return;
        }
        let runtime = self.clone();
        let task_host = Arc::clone(&host);
        let task_root = root.clone();
        let join = tokio::spawn(async move {
            runtime.observer_ticker(task_host, task_root).await;
        });
        tickers.insert(root, join);
    }

    async fn observer_ticker(&self, host: Arc<ObserverHost>, root: String) {
        let interval = Duration::from_millis(host.engine.config().tick_ms.max(MIN_TICK_MS));
        let mut idle_passes = 0_u32;
        loop {
            if self.inner.shutdown.is_cancelled() {
                return;
            }
            let epoch_before = host
                .ticker_epochs
                .lock()
                .expect("observer ticker epochs")
                .get(&root)
                .copied()
                .unwrap_or(0);
            if self.observer_pass(&host, &root).await {
                idle_passes = 0;
            } else {
                idle_passes = idle_passes.saturating_add(1);
                if idle_passes >= 10 {
                    let any_actor_running = self
                        .collect_tree_session_ids(&root)
                        .await
                        .into_iter()
                        .any(|id| self.is_actor_running(&id));
                    let mut tickers = host.tickers.lock().expect("observer tickers");
                    let epoch_now = host
                        .ticker_epochs
                        .lock()
                        .expect("observer ticker epochs")
                        .get(&root)
                        .copied()
                        .unwrap_or(0);
                    if !any_actor_running
                        && epoch_now == epoch_before
                        && host.engine.registry().active(&root).is_empty()
                    {
                        tickers.remove(&root);
                        return;
                    }
                    idle_passes = 0;
                }
            }
            tokio::select! {
                biased;
                () = self.inner.shutdown.cancelled() => return,
                () = tokio::time::sleep(interval) => {}
            }
        }
    }

    /// Force one observer check for `root_id` (UI `POST /observer/check` and
    /// the `goal_status`/`goal_complete` tools).
    ///
    /// Builds the same tree and goal inputs as the ticker, calls
    /// [`oc_observer::ObserverEngine::check_now`] and applies the verdict through the normal
    /// run path. Missing observer configuration is a [`RuntimeError::Config`];
    /// store/engine failures are [`RuntimeError::Task`].
    ///
    /// When the root has a goal the goal judge runs too, in the goal's own
    /// strict verdict format (`check_goal`). That is the decision `goal_complete`
    /// waits for: its transition is published as `ObserverNotice::Goal`, which
    /// the host persists as `goal.updated`. A terminal goal is skipped, so a
    /// goal cannot be closed twice by two overlapping checks.
    pub async fn request_goal_check(&self, root_id: &str) -> Result<(), RuntimeError> {
        self.request_goal_check_detail(root_id).await.map(|_| ())
    }

    pub(crate) async fn request_goal_check_detail(
        &self,
        root_id: &str,
    ) -> Result<Option<(bool, String)>, RuntimeError> {
        let Some(host) = self.observer_host() else {
            return Err(RuntimeError::Config(
                "observer is not configured; cannot run a goal check".to_owned(),
            ));
        };
        let tree = build_tree(self, root_id).await.map_err(|error| {
            RuntimeError::Task(format!("goal check tree lookup failed: {error}"))
        })?;
        let mut goal = host
            .goals
            .load(root_id)
            .await
            .map_err(|error| RuntimeError::Task(format!("goal check load failed: {error}")))?;
        let mut transition_outcome = None;
        if let Some(ref mut current) = goal
            && !current.status.is_terminal()
        {
            let (jobs, unverified) = self.collect_tree_goal_linkage(root_id).await;
            current.jobs = jobs;
            current.unverified_mutations = unverified;
            let recent = host.engine.recent_outcomes(root_id, 12);
            let mut known = self.recent_message_ids(root_id).await;
            for row in &tree {
                if !known.contains(&row.sid) {
                    known.push(row.sid.clone());
                }
            }
            if let Some(transition) = host
                .engine
                .check_goal(root_id, current, &recent, &known)
                .await
            {
                // Persist synchronously: the notifier's own write is spawned,
                // so without this the caller could read the goal row before
                // the decided status is committed. Same values, so the later
                // notifier write is a no-op in status/rounds/stalls/evidence.
                host.goals.save(&transition.goal).await.map_err(|error| {
                    RuntimeError::Task(format!("goal check save failed: {error}"))
                })?;
                self.record_evaluation(root_id, "goal", transition.applied, &transition.reason)
                    .await;
                transition_outcome = Some((transition.applied, transition.reason.clone()));
                goal = Some(transition.goal);
            }
        }
        let run = host.engine.check_now(root_id, tree, goal).await;
        self.apply_observer_run(root_id, run).await;
        Ok(transition_outcome)
    }

    async fn observer_pass(&self, host: &ObserverHost, root: &str) -> bool {
        let node = match self.inner.config.store.session_node(root).await {
            Ok(node) => node,
            Err(error) => {
                tracing::warn!(root = %root, error = %error, "observer tick: session node lookup failed");
                return false;
            }
        };
        let Some(node) = node else {
            return false;
        };
        host.engine.set_root_context(
            root,
            RootContext {
                agent: Some(node.agent.clone()),
                model: node.model.clone(),
                // Live step from the turn loop (`Runtime::set_step`); `0` for
                // an idle or never-started session.
                step: self.current_step(root).unwrap_or(0),
                step_cap: self.current_step_cap(root),
                steps_remaining: self.current_steps_remaining(root),
                state: Some(node.status.clone()),
            },
        );
        let tree = match build_tree(self, root).await {
            Ok(tree) => tree,
            Err(error) => {
                tracing::warn!(root = %root, error = %error, "observer tick: tree lookup failed");
                return false;
            }
        };
        let active_sessions: Vec<String> = tree
            .iter()
            .filter(|row| row.state == "busy" || row.state == "waiting_permission")
            .map(|row| row.sid.clone())
            .collect();
        let advised = self.advise_context_pressure(&active_sessions).await;
        let any_active_session = tree
            .iter()
            .any(|row| row.state == "busy" || row.state == "waiting_permission");
        let any_active_strips = !host.engine.registry().active(root).is_empty();
        let mut goal: Option<GoalSnapshot> = match host.goals.load(root).await {
            Ok(goal) => goal,
            Err(error) => {
                tracing::warn!(root = %root, error = %error, "observer tick: goal load failed");
                None
            }
        };
        if let Some(ref mut current) = goal
            && !current.status.is_terminal()
        {
            let (jobs, unverified) = self.collect_tree_goal_linkage(root).await;
            current.jobs = jobs;
            current.unverified_mutations = unverified;
        }
        let run = host.engine.tick(root, tree, goal).await;
        let had_run = run.is_some();
        self.apply_observer_run(root, run).await;
        any_active_session || any_active_strips || had_run || advised
    }

    async fn apply_observer_run(&self, root: &str, run: Option<ObserverRun>) {
        // Persist exactly one `observation` row for the evaluation this run
        // represents; a coalesced `Skipped` tick performed no evaluation and
        // records nothing. This is the only write for an observer run, so a
        // goal check records its row separately (see `request_goal_check`).
        self.record_observer_evaluation(root, run.as_ref()).await;
        match run {
            Some(ObserverRun::Verdict { verdict }) => match verdict.action {
                ObserverAction::Nudge => {
                    let target = verdict.target.unwrap_or_default();
                    let text = verdict.message.unwrap_or_default();
                    if target.is_empty() || text.is_empty() {
                        tracing::warn!(root = %root, "observer nudge without target or message");
                        return;
                    }
                    if let Some(host) = self.observer_host() {
                        let active = host.engine.registry().active(root);
                        let waiting_on_subagent = active.iter().any(|strip| {
                            strip.session_id == target
                                && matches!(strip.tool.as_str(), "subagent" | "roster")
                        }) && !active.iter().any(|strip| {
                            strip.session_id == target
                                && !matches!(strip.tool.as_str(), "subagent" | "roster")
                        });
                        if waiting_on_subagent {
                            tracing::debug!(
                                root = %root,
                                target = %target,
                                "skipping observer nudge while session waits on a foreground subagent"
                            );
                            return;
                        }
                    }
                    if let Err(error) = self.observer_synthetic(&target, &text, root).await {
                        tracing::warn!(root = %root, target = %target, error = %error, "observer nudge enqueue failed");
                        return;
                    }
                    if target != root
                        && let Err(error) = self.notify_local(root).await
                    {
                        tracing::warn!(root = %root, error = %error, "observer nudge root notify failed");
                    }
                }
                ObserverAction::Inspect => {
                    let target = verdict.target.unwrap_or_default();
                    self.observer_inspect(root, &target, &verdict.reason).await;
                }
                ObserverAction::None
                | ObserverAction::Repair
                | ObserverAction::GoalDone
                | ObserverAction::GoalBlocked
                | ObserverAction::GoalFailed => {
                    // No intervention requested; the verdict row is already
                    // recorded by `record_observer_evaluation`. Repair actions
                    // are applied by the `ObserverRun::Repair` arm below; a raw
                    // verdict with action=Repair carries no executor outcome.
                    // Goal verdicts are applied by the separate `check_goal`
                    // path in `request_goal_check` and the ticker's goal check.
                }
            },
            Some(ObserverRun::Repair { verdict, outcome }) => {
                // Every repair arm, including `request_budget_extension`, is
                // applied by the runtime repair worker, which answers with the
                // real verdict: the engine only reaches this point with
                // `applied: true`, and the grant (or the refusal) already
                // happened before the receipt was sent.
                tracing::debug!(
                    root = %root,
                    target = %verdict.target.unwrap_or_default(),
                    applied = outcome.applied,
                    detail = outcome.detail.as_deref().unwrap_or_default(),
                    "observer repair dispatched"
                );
            }
            Some(ObserverRun::Rejected { action, reason }) => {
                tracing::warn!(root = %root, action = action.as_str(), reason = %reason, "observer verdict rejected");
            }
            Some(ObserverRun::Escalated { reason, .. }) => {
                tracing::warn!(root = %root, reason = %reason, "observer repair budget exhausted");
            }
            Some(ObserverRun::Unavailable { reason }) => {
                tracing::warn!(root = %root, reason = %reason, "observer unavailable");
            }
            Some(ObserverRun::Skipped { reason }) => {
                tracing::trace!(root = %root, reason = ?reason, "observer tick skipped");
            }
            None => {}
        }
    }

    /// Persist one `observation` row for one model-backed evaluation.
    ///
    /// `observation` is documented as the flight-strip ledger, but before this
    /// write it stayed empty no matter how many ticks ran: the registry is
    /// memory-only and nothing ever mirrored a strip to a row. One row is
    /// written per evaluation, never per event; a coalesced tick performed no
    /// evaluation and is not recorded.
    ///
    /// The row is honest about what it is: `tool = "observer"`, `synthetic`
    /// (no agent declared it), no tool call, and zero expectation clocks, since
    /// an evaluation has no declared duration. It is settled immediately so the
    /// ledger does not fill with rows stuck in `running`.
    async fn record_evaluation(&self, root: &str, kind: &str, ok: bool, reason: &str) {
        let id = oc_types::ObservationId::new().into_inner();
        let now = oc_types::now_millis();
        let store = &self.inner.config.store;
        let new = oc_store::NewObservation {
            id: id.clone(),
            root_id: root.to_owned(),
            session_id: root.to_owned(),
            tool_call_id: String::new(),
            tool: "observer".to_owned(),
            why: format!("observer evaluation: {kind}"),
            expect_s: 0,
            intervene_s: 0,
            started: now,
            parent_call: None,
            synthetic: true,
        };
        let state = if ok { "ok" } else { "error" };
        if let Err(error) = store
            .record_settled_observation(new, state, Some(reason), now)
            .await
        {
            tracing::warn!(root = %root, %error, "observer evaluation row write failed");
        }
    }

    /// Record the evaluation a [`ObserverRun`] represents, if any.
    async fn record_observer_evaluation(&self, root: &str, run: Option<&ObserverRun>) {
        let Some(run) = run else {
            return;
        };
        let (kind, reason, ok) = match run {
            // Coalescing means no evaluation happened; nothing to record.
            ObserverRun::Skipped { .. } => return,
            ObserverRun::Verdict { verdict } => {
                (verdict.action.as_str(), verdict.reason.as_str(), true)
            }
            ObserverRun::Repair { verdict, outcome } => {
                ("repair", verdict.reason.as_str(), outcome.applied)
            }
            ObserverRun::Rejected { action, reason } => (action.as_str(), reason.as_str(), false),
            ObserverRun::Escalated { reason, .. } => ("escalated", reason.as_str(), false),
            ObserverRun::Unavailable { reason } => ("unavailable", reason.as_str(), false),
        };
        self.record_evaluation(root, kind, ok, reason).await;
    }

    /// Recent message and tool-call ids across the root's session tree, as
    /// goal-evidence candidates.
    ///
    /// `goal_complete` can be invoked by `root`, peer `organizer`, `foreman`,
    /// or a child session; collecting recent ids across the tree avoids
    /// rejecting valid coordinator/worker evidence ids.
    async fn recent_message_ids(&self, root: &str) -> Vec<String> {
        let mut sessions = self.collect_tree_session_ids(root).await;
        if !sessions.iter().any(|sid| sid == root) {
            sessions.insert(0, root.to_owned());
        }
        let mut ids = Vec::new();
        for sid in sessions {
            let query = oc_store::MessageQuery {
                session_id: sid.clone(),
                limit: 25,
                order: oc_store::Order::Desc,
                cursor: None,
                kind: None,
            };
            match self.inner.config.store.list_messages(query).await {
                Ok(page) => {
                    for item in &page.items {
                        if let Some(id) = item.get("id").and_then(serde_json::Value::as_str)
                            && !ids.iter().any(|existing| existing == id)
                        {
                            ids.push(id.to_owned());
                        }
                        if let Some(parts) =
                            item.get("content").and_then(serde_json::Value::as_array)
                        {
                            for part in parts {
                                if part.get("type").and_then(serde_json::Value::as_str)
                                    == Some("tool")
                                    && let Some(call_id) =
                                        part.get("id").and_then(serde_json::Value::as_str)
                                    && !ids.iter().any(|existing| existing == call_id)
                                {
                                    ids.push(call_id.to_owned());
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(root = %root, session = %sid, %error, "goal check: message id lookup failed");
                }
            }
        }
        ids
    }

    /// Record execution-level host flags so the next tick sees them.
    pub(crate) async fn note_observer_execution(&self, session: &str, failed: bool) {
        let Some(engine) = self.observer() else {
            return;
        };
        let root = match self.inner.config.store.session_node(session).await {
            Ok(Some(node)) => node.root_id,
            Ok(None) => session.to_owned(),
            Err(error) => {
                tracing::warn!(session = %session, error = %error, "observer host event: node lookup failed");
                session.to_owned()
            }
        };
        let flag = if failed {
            HostFlag::ExecutionFailed
        } else {
            HostFlag::ExecutionInterrupted
        };
        engine.note_host_event(&root, flag);
        self.ensure_observer_ticker(&root).await;
    }

    /// Produce a compact status digest for `target` and record it as a settled
    /// `"digest"` strip in the observer registry so the next tick sees it.
    async fn observer_inspect(&self, root: &str, target: &str, reason: &str) {
        let Some(engine) = self.observer() else {
            return;
        };
        let target_session = if target.is_empty() { root } else { target };
        let status = match self.inner.config.store.session_node(target_session).await {
            Ok(Some(node)) => format!("state={} agent={}", node.status, node.agent),
            Ok(None) => "state=unknown".to_owned(),
            Err(_) => "state=error".to_owned(),
        };
        let query = oc_store::MessageQuery {
            session_id: target_session.to_owned(),
            limit: 5,
            order: oc_store::Order::Desc,
            cursor: None,
            kind: None,
        };
        let latest = match self.inner.config.store.list_messages(query).await {
            Ok(page) => page
                .items
                .first()
                .and_then(|msg| {
                    let kind = msg.get("type").and_then(serde_json::Value::as_str)?;
                    let id = msg
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    Some(format!("latest={kind}({id}) count={}", page.items.len()))
                })
                .unwrap_or_else(|| "latest=none".to_owned()),
            Err(_) => "latest=error".to_owned(),
        };
        let summary = format!("{status} {latest}");
        let call_id = format!("inspect_{}", oc_types::ObservationId::new().into_inner());
        let strip = oc_observer::FlightStrip {
            id: oc_types::ObservationId::new().into_inner(),
            root_id: root.to_owned(),
            session_id: target_session.to_owned(),
            agent: "observer".to_owned(),
            tool_call_id: call_id.clone(),
            tool: "digest".to_owned(),
            why: format!("inspect {target_session}: {reason}"),
            expect_s: 1,
            intervene_s: 3,
            started_ms: oc_types::now_millis(),
            settled_ms: None,
            started_mono_ms: Some(oc_observer::clock::process_mono_ms()),
            settled_mono_ms: None,
            state: oc_observer::StripState::Running,
            outcome: None,
            parent_call: None,
            depth: 0,
            retryable: true,
            retry_of: None,
        };
        engine.observe_start(strip);
        engine.observe_settle(&call_id, oc_observer::StripState::Ok, Some(&summary));
    }
}

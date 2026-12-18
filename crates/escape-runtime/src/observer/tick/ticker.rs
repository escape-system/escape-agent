use std::sync::Arc;
use std::time::Duration;

use escape_observer::{GoalSnapshot, HostFlag, RootContext};

use crate::observer::MIN_TICK_MS;
use crate::observer::host::ObserverHost;
use crate::observer::strips::build_tree;
use crate::runtime::Runtime;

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
}

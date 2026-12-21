use crate::observer::strips::build_tree;
use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Force one observer check for `root_id` (UI `POST /observer/check` and
    /// the `goal_status`/`goal_complete` tools).
    ///
    /// Builds the same tree and goal inputs as the ticker, calls
    /// [`escape_observer::ObserverEngine::check_now`] and applies the verdict through the normal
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
        let transitioned_terminal =
            transition_outcome.is_some() && goal.as_ref().is_some_and(|g| g.status.is_terminal());
        if !transitioned_terminal {
            let run = host.engine.check_now(root_id, tree, goal).await;
            self.apply_observer_run(root_id, run).await;
        }
        Ok(transition_outcome)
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
            let query = escape_store::MessageQuery {
                session_id: sid.clone(),
                limit: 25,
                order: escape_store::Order::Desc,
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
}

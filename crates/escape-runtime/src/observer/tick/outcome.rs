use escape_observer::{ObserverAction, ObserverRun};

use crate::runtime::Runtime;

impl Runtime {
    pub(super) async fn apply_observer_run(&self, root: &str, run: Option<ObserverRun>) {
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
        let query = escape_store::MessageQuery {
            session_id: target_session.to_owned(),
            limit: 5,
            order: escape_store::Order::Desc,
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
        let call_id = format!(
            "inspect_{}",
            escape_types::ObservationId::new().into_inner()
        );
        let strip = escape_observer::FlightStrip {
            id: escape_types::ObservationId::new().into_inner(),
            root_id: root.to_owned(),
            session_id: target_session.to_owned(),
            agent: "observer".to_owned(),
            tool_call_id: call_id.clone(),
            tool: "digest".to_owned(),
            why: format!("inspect {target_session}: {reason}"),
            expect_s: 1,
            intervene_s: 3,
            started_ms: escape_types::now_millis(),
            settled_ms: None,
            started_mono_ms: Some(escape_observer::clock::process_mono_ms()),
            last_progress_ms: None,
            settled_mono_ms: None,
            state: escape_observer::StripState::Running,
            outcome: None,
            parent_call: None,
            depth: 0,
            retryable: true,
            retry_of: None,
        };
        engine.observe_start(strip);
        engine.observe_settle(&call_id, escape_observer::StripState::Ok, Some(&summary));
    }
}

use escape_observer::ObserverRun;

use crate::runtime::Runtime;

impl Runtime {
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
    pub(super) async fn record_evaluation(&self, root: &str, kind: &str, ok: bool, reason: &str) {
        let id = escape_types::ObservationId::new().into_inner();
        let now = escape_types::now_millis();
        let store = &self.inner.config.store;
        let new = escape_store::NewObservation {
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
    pub(super) async fn record_observer_evaluation(&self, root: &str, run: Option<&ObserverRun>) {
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
}

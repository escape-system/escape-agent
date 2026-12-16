use oc_observer::RepairOutcome;
use oc_store::Order;
use oc_types::InterruptReason;

use crate::runtime::{Runtime, RuntimeError};

use super::{applied, refused};

struct RestartGuard {
    runtime: Runtime,
    session_id: String,
}

impl Drop for RestartGuard {
    fn drop(&mut self) {
        self.runtime
            .inner
            .subagents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restarting
            .remove(&self.session_id);
        self.runtime.inner.roster_wake.notify_waiters();
    }
}

impl Runtime {
    pub(super) async fn apply_interrupt(
        &self,
        session_id: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        if self
            .interrupt_with_reason(session_id, InterruptReason::Superseded)
            .await?
        {
            Ok(applied(format!(
                "interrupted the execution in {session_id}"
            )))
        } else {
            Ok(refused(format!(
                "interrupt found no running execution or queued input for {session_id}"
            )))
        }
    }

    pub(super) fn apply_cancel_tool(&self, tool_call_id: &str) -> RepairOutcome {
        let cancelled = self.cancel_tool_call(tool_call_id);
        if cancelled == 0 {
            tracing::debug!(
                tool_call_id = %tool_call_id,
                "observer cancel_tool found no running tool call"
            );
            refused(format!(
                "cancel_tool found no running tool call {tool_call_id}"
            ))
        } else {
            applied(format!(
                "cancelled {cancelled} tool call(s) of {tool_call_id}"
            ))
        }
    }

    pub(super) async fn apply_restart_subagent(
        &self,
        session_id: &str,
        note: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let session_row = self.inner.config.store.session_node(session_id).await?;
        match session_row {
            Some(row) if row.depth > 0 && row.parent_id.is_some() => {}
            Some(_) => {
                return Ok(refused(format!(
                    "restart_subagent skipped: {session_id} is a root session"
                )));
            }
            None => {
                return Ok(refused(format!(
                    "restart_subagent skipped: session {session_id} was not found"
                )));
            }
        }
        let Some(prompt) = self.session_text(session_id, "user", Order::Asc).await? else {
            tracing::warn!(
                session = %session_id,
                "restart_subagent skipped: the child has no user prompt to replay"
            );
            return Ok(refused(format!(
                "restart_subagent skipped: {session_id} has no user prompt to replay"
            )));
        };
        let text = format!("{prompt}\n\n[observer restart] {note}");
        let root = self.session_root(session_id).await?;

        {
            self.inner
                .subagents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .restarting
                .insert(session_id.to_owned());
        }
        let _restart_guard = RestartGuard {
            runtime: self.clone(),
            session_id: session_id.to_owned(),
        };

        if !self
            .interrupt_with_reason(session_id, InterruptReason::Superseded)
            .await?
        {
            tracing::debug!(session = %session_id, "observer restart found no running execution");
        }
        let _ = self
            .wait_idle(session_id, std::time::Duration::from_secs(5))
            .await;
        if self.observer_synthetic(session_id, &text, &root).await? {
            Ok(applied(format!("replayed the prompt of {session_id}")))
        } else {
            Ok(refused(format!(
                "restart_subagent skipped: an observer synthetic is already pending for {session_id}"
            )))
        }
    }

    pub(super) async fn apply_compact(
        &self,
        session_id: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        if self.pending_compaction(session_id).await? {
            return Ok(refused(format!(
                "compact_context skipped: a compaction is already queued for {session_id}"
            )));
        }
        self.observer_compaction(session_id, None).await?;
        // The receipt covers what the runtime owns: the request is durable and
        // the actor is woken. Awaited completion would block this worker for a
        // whole model call, so the detail says "queued", not "compacted".
        Ok(applied(format!(
            "queued a compaction for {session_id}; it runs at the next step boundary"
        )))
    }

    pub(super) async fn apply_repost(
        &self,
        session_id: &str,
        text: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let text = if text.is_empty() {
            let Some(text) = self.session_text(session_id, "user", Order::Desc).await? else {
                tracing::warn!(
                    session = %session_id,
                    "repost skipped: the session has no user prompt to re-deliver"
                );
                return Ok(refused(format!(
                    "repost skipped: {session_id} has no user prompt to re-deliver"
                )));
            };
            text
        } else {
            text.to_owned()
        };
        if self.has_pending_retry(session_id).await {
            tracing::info!(
                session = %session_id,
                "repost skipped: a transient retry timer is already pending"
            );
            return Ok(refused(format!(
                "repost skipped: {session_id} already has a scheduled retry"
            )));
        }
        if self.has_pending_deliverable(session_id).await? {
            tracing::info!(
                session = %session_id,
                "repost skipped: the session already has pending input"
            );
            return Ok(refused(format!(
                "repost skipped: {session_id} already has pending input"
            )));
        }
        // The running prompt has already left the inbox, so the guard above
        // cannot see it. Re-injecting it mid-turn would execute the same
        // instructions twice.
        if !self.is_idle(session_id).await? {
            tracing::info!(
                session = %session_id,
                "repost skipped: a turn is already running"
            );
            return Ok(refused(format!(
                "repost skipped: a turn is already running in {session_id}"
            )));
        }
        let root = self.session_root(session_id).await?;
        if self.observer_synthetic(session_id, &text, &root).await? {
            Ok(applied(format!("re-delivered the prompt to {session_id}")))
        } else {
            Ok(refused(format!(
                "repost skipped: an observer synthetic is already pending for {session_id}"
            )))
        }
    }

    /// Grant extra steps and answer with the grant's real result.
    ///
    /// [`Self::grant_step_budget`] is the decision, so the receipt is derived
    /// from it: a session with no running turn is a refusal, never a success.
    pub(super) async fn apply_budget_extension(
        &self,
        session_id: &str,
        steps: Option<u32>,
    ) -> Result<RepairOutcome, RuntimeError> {
        let requested = steps.unwrap_or_else(|| self.configured_extension_steps());
        let Some(granted) = self.grant_step_budget(session_id, requested) else {
            let reason = if self.is_actor_running(session_id) {
                "exhausted step budget ceiling"
            } else {
                "has no running turn to extend"
            };
            return Ok(refused(format!(
                "request_budget_extension refused: {session_id} {reason}"
            )));
        };
        let root = self.session_root(session_id).await?;
        let notice = format!(
            "Step budget extended (+{granted} steps granted by observer). \
             Continue deepening your investigation or verification methodically."
        );
        if let Err(error) = self.observer_synthetic(session_id, &notice, &root).await {
            // The grant already happened; only its notice failed. Say so
            // instead of pretending the whole repair was refused.
            tracing::warn!(
                session = %session_id,
                error = %error,
                "observer budget grant notice failed"
            );
            return Ok(applied(format!(
                "granted {granted} extra steps to {session_id}; the notice could not be queued: {error}"
            )));
        }
        Ok(applied(format!(
            "granted {granted} extra steps to {session_id}"
        )))
    }
}

use escape_observer::RepairOutcome;
use escape_store::Order;
use escape_types::InterruptReason;

use crate::runtime::{Runtime, RuntimeError};

use super::{applied, refused, stale};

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
        let keys = Self::ladder_keys(session_id, session_id, None, &[]);
        let permit = match self
            .destructive_guard("interrupt", session_id, session_id, None, &keys, true, true)
            .await
        {
            Ok(permit) => permit,
            Err(outcome) => return Ok(outcome),
        };
        if self
            .interrupt_with_reason(session_id, InterruptReason::Superseded)
            .await?
        {
            self.mark_destructive("interrupt", session_id, None, &keys);
            Ok(applied(format!(
                "interrupted the execution in {session_id} (checkpoint {})",
                permit.id.as_str()
            )))
        } else {
            Ok(refused(format!(
                "interrupt found no running execution or queued input for {session_id}"
            )))
        }
    }

    pub(super) async fn apply_cancel_tool(
        &self,
        target: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let preview = self.resolve_tool_cancel_target(target);
        let preview_session = preview
            .as_ref()
            .map_or_else(|| target.to_owned(), |(_, session)| session.clone());
        let preview_call = preview.as_ref().map(|(call, _)| call.clone());
        let preview_keys =
            Self::ladder_keys(target, &preview_session, preview_call.as_deref(), &[]);
        if let Some(outcome) =
            self.duplicate_destructive_guard("cancel_tool", target, &preview_keys)
        {
            return Ok(outcome);
        }
        let Some((call_id, session_id)) = preview else {
            tracing::debug!(
                tool_call_id = %target,
                "observer cancel_tool found no running tool call"
            );
            return Ok(stale(format!(
                "cancel_tool found no running tool call {target}"
            )));
        };
        let keys = Self::ladder_keys(target, &session_id, Some(&call_id), &[]);
        let permit = match self
            .destructive_guard(
                "cancel_tool",
                target,
                &session_id,
                Some(&call_id),
                &keys,
                true,
                true,
            )
            .await
        {
            Ok(permit) => permit,
            Err(outcome) => return Ok(outcome),
        };
        let cancelled = self.cancel_tool_call(&call_id);
        if cancelled == 0 {
            tracing::debug!(
                tool_call_id = %call_id,
                "observer cancel_tool found no running tool call"
            );
            Ok(stale(format!(
                "cancel_tool found no running tool call {call_id}"
            )))
        } else {
            self.mark_destructive("cancel_tool", &session_id, Some(&call_id), &keys);
            Ok(applied(format!(
                "cancelled {cancelled} tool call(s) of {call_id} (checkpoint {})",
                permit.id.as_str()
            )))
        }
    }

    pub(super) async fn apply_restart_subagent(
        &self,
        session_id: &str,
        note: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let session_row = self.inner.config.store.session_node(session_id).await?;
        match session_row {
            Some(row) if row.depth > 0 || row.parent_id.is_some() || row.peer_id.is_some() => {}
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
        let keys = Self::ladder_keys(session_id, session_id, None, &[]);
        if let Some(outcome) =
            self.duplicate_destructive_guard("restart_subagent", session_id, &keys)
        {
            return Ok(outcome);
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
        let permit = match self
            .destructive_guard(
                "restart_subagent",
                session_id,
                session_id,
                None,
                &keys,
                true,
                true,
            )
            .await
        {
            Ok(permit) => permit,
            Err(outcome) => return Ok(outcome),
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
        if let Err(err) = self
            .wait_idle(session_id, std::time::Duration::from_secs(5))
            .await
        {
            tracing::warn!(session = %session_id, %err, "restart_subagent aborted: child did not settle idle in time");
            return Ok(refused(format!(
                "restart_subagent deferred: {session_id} did not settle idle within 5s"
            )));
        }
        // Always enqueue the restart replay unconditionally (bypassing the
        // nudge duplicate guard) so interrupting a child that already had a
        // pending nudge can never leave it permanently dead.
        self.observer_synthetic_force(session_id, &text, &root)
            .await?;
        self.mark_destructive("restart_subagent", session_id, None, &keys);
        Ok(applied(format!(
            "replayed the prompt of {session_id} (checkpoint {})",
            permit.id.as_str()
        )))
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
        let keys = Self::ladder_keys(session_id, session_id, None, &[]);
        let permit = match self
            .destructive_guard(
                "compact_context",
                session_id,
                session_id,
                None,
                &keys,
                false,
                false,
            )
            .await
        {
            Ok(permit) => permit,
            Err(outcome) => return Ok(outcome),
        };
        self.observer_compaction(session_id, None).await?;
        self.mark_destructive("compact_context", session_id, None, &keys);
        // The receipt covers what the runtime owns: the request is durable and
        // the actor is woken. Awaited completion would block this worker for a
        // whole model call, so the detail says "queued", not "compacted".
        Ok(applied(format!(
            "queued a compaction for {session_id} after checkpoint {}; it runs at the next step boundary",
            permit.id.as_str()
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
            return Ok(stale(format!(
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

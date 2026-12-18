use std::sync::Arc;
use std::sync::atomic::Ordering;

use escape_types::SessionInfo;
use serde_json::Value;

use crate::turn;

use super::{ActorHandle, CancelToken, Runtime, RuntimeError};

impl Runtime {
    /// Mirror the in-flight step number into the session's actor.
    ///
    /// The counter is best-effort observability: a session without an actor
    /// (idle, or never started) has no step and the call is a no-op.
    pub(crate) fn set_step(&self, session: &str, step: u32) {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        if let Some(handle) = handle {
            handle.step.store(step, Ordering::SeqCst);
        }
    }

    /// The in-flight step number for `session`, or `None` when the session has
    /// no actor. An idle/unstarted session yields `None`, which the observer
    /// renders as step `0`.
    pub(crate) fn current_step(&self, session: &str) -> Option<u32> {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        handle.map(|handle| handle.step.load(Ordering::SeqCst))
    }

    /// Publish the live step cap for the observer. `0` means "unknown" (idle
    /// or never-started session) and is omitted on the observer input wire.
    pub(crate) fn set_step_budget(&self, session: &str, cap: u32) {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        if let Some(handle) = handle {
            handle.step_cap.store(cap, Ordering::SeqCst);
        }
    }

    pub(crate) fn set_budget_headroom(&self, session: &str, headroom: u32) {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        if let Some(handle) = handle {
            handle.budget_headroom.store(headroom, Ordering::SeqCst);
        }
    }

    /// Grant extra steps to an active turn (consumed at the next step boundary),
    /// clamped to remaining policy headroom. Returns `Some(granted)` or `None` if refused.
    pub(crate) fn grant_step_budget(&self, session: &str, steps: u32) -> Option<u32> {
        if steps == 0 {
            return None;
        }
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        }?;
        if !handle.running.load(Ordering::SeqCst) {
            return None;
        }
        let mut avail = handle.budget_headroom.load(Ordering::SeqCst);
        let granted = loop {
            if avail == 0 {
                return None;
            }
            let grant = steps.min(avail);
            match handle.budget_headroom.compare_exchange_weak(
                avail,
                avail - grant,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break grant,
                Err(actual) => avail = actual,
            }
        };
        handle.extra_steps.fetch_add(granted, Ordering::SeqCst);
        Some(granted)
    }

    /// Drain any step grant accumulated while the previous step ran.
    pub(crate) fn take_granted_steps(&self, session: &str) -> u32 {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        handle.map_or(0, |handle| handle.extra_steps.swap(0, Ordering::SeqCst))
    }

    /// Reset all live step counters and pending observer grants at turn exit.
    pub(crate) fn reset_step_budget(&self, session: &str) {
        self.set_step(session, 0);
        self.set_step_budget(session, 0);
        self.set_budget_headroom(session, 0);
        let _ = self.take_granted_steps(session);
    }

    pub(crate) fn current_step_cap(&self, session: &str) -> Option<u32> {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        handle.and_then(|handle| {
            let cap = handle.step_cap.load(Ordering::SeqCst);
            (cap > 0).then_some(cap)
        })
    }

    pub(crate) fn current_steps_remaining(&self, session: &str) -> Option<u32> {
        let handle = {
            let actors = self.inner.actors.lock().expect("actor map");
            actors.get(session).cloned()
        };
        handle.and_then(|handle| {
            let cap = handle.step_cap.load(Ordering::SeqCst);
            let step = handle.step.load(Ordering::SeqCst);
            if cap == 0 {
                return None;
            }
            Some(cap.saturating_sub(step))
        })
    }

    pub(crate) async fn is_idle(&self, session: &str) -> Result<bool, RuntimeError> {
        if self.is_actor_running(session) {
            return Ok(false);
        }
        if self.next_deliverable(session).await?.is_some() {
            return Ok(false);
        }
        // Re-check after awaiting the DB read: the actor may have started, set `running = true`,
        // and promoted (removed) the inbox row while `next_deliverable` was in flight.
        if self.is_actor_running(session) {
            return Ok(false);
        }
        Ok(true)
    }

    /// Whether a deliverable inbox row may be promoted as the next execution.
    ///
    /// Both `steer` and `queue` start a turn when a session is idle (and run FIFO
    /// when a running turn ends). Mid-turn injection (`turn::run::promote_steers`)
    /// promotes only `steer`, keeping `queue` rows queued until the current turn
    /// completes.
    pub(crate) fn delivery_admittable(item: &Value) -> bool {
        let delivery = item.get("delivery").and_then(Value::as_str);
        matches!(delivery, Some("steer" | "queue") | None)
    }

    /// Next deliverable inbox row respecting compaction priority and idle FIFO.
    ///
    /// Order within deliverable rows (`user`, `synthetic`, `peer`, `observer`,
    /// `compaction` with `steer`, `queue`, or absent delivery):
    /// 1. Earliest `delivery: "steer"` `compaction` row (so `/compact`, `/compaction`,
    ///    and `/compress` preempt already-queued prompts when starting from idle
    ///    and keep those prompts verbatim after the summary).
    /// 2. Earliest remaining deliverable row in strict `enqueued_seq` FIFO order
    ///    (both `steer` and `queue` run FIFO once a session is idle; mid-turn
    ///    step boundaries promote only `steer`).
    ///
    /// `move` still has no runtime handler and is skipped.
    pub(crate) async fn next_deliverable(
        &self,
        session: &str,
    ) -> Result<Option<Value>, RuntimeError> {
        let items = self.inner.config.store.list_inbox(session).await?;
        let deliverable_items: Vec<Value> = items
            .into_iter()
            .filter(|item| {
                let deliverable = matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("user" | "synthetic" | "peer" | "observer" | "compaction")
                );
                deliverable && Self::delivery_admittable(item)
            })
            .collect();
        if let Some(compaction) = deliverable_items.iter().find(|item| {
            item.get("type").and_then(Value::as_str) == Some("compaction")
                && item.get("delivery").and_then(Value::as_str) == Some("steer")
        }) {
            return Ok(Some(compaction.clone()));
        }
        Ok(deliverable_items.into_iter().next())
    }

    pub(crate) fn parse_session(value: &Value) -> Result<SessionInfo, RuntimeError> {
        serde_json::from_value(value.clone())
            .map_err(|error| RuntimeError::InvalidSession(error.to_string()))
    }

    /// All sessions, newest first, using keyset pagination.
    pub(crate) async fn list_all_sessions(&self) -> Result<Vec<Value>, RuntimeError> {
        let mut cursor = None;
        let mut out = Vec::new();
        loop {
            let page = self
                .inner
                .config
                .store
                .list_sessions(escape_store::SessionQuery {
                    limit: 200,
                    order: escape_store::Order::Desc,
                    cursor,
                    ..escape_store::SessionQuery::default()
                })
                .await?;
            out.extend(page.items);
            match page.cursor.next {
                Some(next) => cursor = Some(next),
                None => return Ok(out),
            }
        }
    }

    /// Every stored message for one session, oldest first.
    pub(crate) async fn list_all_messages(
        &self,
        session: &str,
    ) -> Result<Vec<Value>, RuntimeError> {
        let mut cursor = None;
        let mut out = Vec::new();
        loop {
            let page = self
                .inner
                .config
                .store
                .list_messages(escape_store::MessageQuery {
                    session_id: session.to_owned(),
                    limit: 200,
                    order: escape_store::Order::Asc,
                    cursor,
                    kind: None,
                })
                .await?;
            out.extend(page.items);
            match page.cursor.next {
                Some(next) => cursor = Some(next),
                None => return Ok(out),
            }
        }
    }

    pub(crate) async fn load_context(
        &self,
        session: &str,
    ) -> Result<Vec<escape_llm::LlmMessage>, RuntimeError> {
        let messages = self.list_all_messages(session).await?;
        Ok(crate::prompt::messages_from_store(&messages))
    }

    /// Internal turn entry point lives in `turn.rs`.
    pub(crate) async fn run_execution(
        &self,
        session: &str,
        item: &Value,
        cancel: &Arc<CancelToken>,
        handle: &Arc<ActorHandle>,
    ) -> Result<(), RuntimeError> {
        Box::pin(turn::run_execution(self, session, item, cancel, handle)).await
    }
}

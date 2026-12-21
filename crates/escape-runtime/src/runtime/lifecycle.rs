use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use escape_types::InterruptReason;

use super::{ActorHandle, Runtime, RuntimeError};

impl Runtime {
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
            Ok(outcome) => {
                self.start_observer_worker();
                self.schedule_boot_recovery_resumes(outcome.interrupted.clone())
                    .await;
                self.schedule_mission_recovery_resumes(
                    &outcome.missions,
                    &outcome.interrupted,
                    &outcome.inbox_woken,
                )
                .await;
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
        // Hold actor wakeups while a planned self-update snapshots state; the
        // inbox row is already durable and will drain automatically post-boot.
        if self.inner.update_draining.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.ensure_actor(session_id);
        Ok(())
    }

    /// Detach every backgroundable foreground wait for `session_id`.
    ///
    /// Returns `Ok(true)` when at least one registered wait transitioned from
    /// `foreground` to `detached`; an absent or idle session, or one with no
    /// backgroundable wait, returns `Ok(false)`. Repeated calls are idempotent.
    /// The waits keep running and settle on their real terminal state.
    pub fn request_background(&self, session_id: &str) -> Result<bool, RuntimeError> {
        let detached = self.detach_session_waits(session_id);
        let noop = detached.is_empty();
        let detached_ids: Vec<String> = detached
            .iter()
            .map(|wait| wait.id.as_str().to_owned())
            .collect();
        self.spawn_wait_background_requested(session_id.to_owned(), detached_ids, noop);
        if !noop {
            self.inner.roster_wake.notify_waiters();
        }
        Ok(!noop)
    }

    pub(crate) fn is_actor_running(&self, session_id: &str) -> bool {
        let actors = self.inner.actors.lock().expect("actor map");
        actors
            .get(session_id)
            .is_some_and(|handle| handle.running.load(Ordering::SeqCst))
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
        self.inner.automations.lock().expect("automations").take();
        self.stop_observer();
    }
}

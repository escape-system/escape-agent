//! Per-session Wait Manager (`docs/34-mission-runtime.md` §4.2).
//!
//! Every foreground shell/subagent wait registers a [`WaitInfo`] here. The
//! registry owns atomic first-wins state transitions (`foreground ->
//! detached | completed | failed | cancelled | timeout`, `detached ->
//! completed | failed | cancelled`, terminal absorbing) and a per-wait detach
//! channel. `request_background` detaches every backgroundable foreground wait
//! of one session; the tools race their job/child wait against the channel.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use escape_types::payload::SessionWaitUpdated;
use escape_types::{WaitId, WaitInfo, WaitKind, WaitStatus, now_millis};
use tokio::sync::watch;

use super::{Inner, Runtime, RuntimeError};

struct WaitRecord {
    info: WaitInfo,
    detach_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct SessionWaits {
    directory: String,
    entries: Vec<WaitRecord>,
}

/// In-memory wait registry. Transitions happen under the runtime's `waits`
/// mutex, so compare-and-set is atomic across tool tasks and HTTP handlers.
#[derive(Default)]
pub(crate) struct WaitManager {
    sessions: HashMap<String, SessionWaits>,
}

fn transition_allowed(from: WaitStatus, to: WaitStatus) -> bool {
    match from {
        WaitStatus::Foreground => matches!(
            to,
            WaitStatus::Detached
                | WaitStatus::Completed
                | WaitStatus::Failed
                | WaitStatus::Cancelled
                | WaitStatus::Timeout
        ),
        WaitStatus::Detached => matches!(
            to,
            WaitStatus::Completed | WaitStatus::Failed | WaitStatus::Cancelled
        ),
        WaitStatus::Completed
        | WaitStatus::Failed
        | WaitStatus::Cancelled
        | WaitStatus::Timeout => false,
    }
}

impl WaitManager {
    pub(crate) fn register(
        &mut self,
        session_id: &str,
        directory: &str,
        info: WaitInfo,
    ) -> watch::Receiver<bool> {
        let (detach_tx, detach_rx) = watch::channel(info.status == WaitStatus::Detached);
        let session = self
            .sessions
            .entry(session_id.to_owned())
            .or_insert_with(|| SessionWaits {
                directory: directory.to_owned(),
                entries: Vec::new(),
            });
        if !directory.is_empty() {
            directory.clone_into(&mut session.directory);
        }
        session.entries.push(WaitRecord { info, detach_tx });
        detach_rx
    }

    /// Detach every backgroundable foreground wait of `session_id`, preserving
    /// creation order. Returns the session directory and the detached waits.
    pub(crate) fn detach_session(
        &mut self,
        session_id: &str,
        now: i64,
    ) -> Option<(String, Vec<WaitInfo>)> {
        let session = self.sessions.get_mut(session_id)?;
        let mut detached = Vec::new();
        for record in &mut session.entries {
            if record.info.status == WaitStatus::Foreground && record.info.can_background {
                record.info.status = WaitStatus::Detached;
                record.info.detached = Some(now);
                let _ = record.detach_tx.send(true);
                detached.push(record.info.clone());
            }
        }
        if detached.is_empty() {
            return None;
        }
        Some((session.directory.clone(), detached))
    }

    /// Atomically locks a foreground wait against detach before an async
    /// post-completion step (`suppress_notification_for`), returning the
    /// status observed (`Foreground` when locked, `Detached` if detach won).
    pub(crate) fn lock_foreground_for_settle(
        &mut self,
        session_id: &str,
        wait_id: &WaitId,
    ) -> Option<WaitStatus> {
        let session = self.sessions.get_mut(session_id)?;
        let record = session
            .entries
            .iter_mut()
            .find(|record| &record.info.id == wait_id)?;
        match record.info.status {
            WaitStatus::Foreground => {
                record.info.can_background = false;
                Some(WaitStatus::Foreground)
            }
            other => Some(other),
        }
    }

    pub(crate) fn settle(
        &mut self,
        session_id: &str,
        wait_id: &WaitId,
        status: WaitStatus,
        reason: Option<&str>,
        now: i64,
        only_foreground: bool,
    ) -> Option<(String, WaitInfo, WaitStatus)> {
        let session = self.sessions.get_mut(session_id)?;
        let index = session
            .entries
            .iter()
            .position(|record| &record.info.id == wait_id)?;
        let previous = session.entries[index].info.status;
        if only_foreground && previous != WaitStatus::Foreground {
            return None;
        }
        if !transition_allowed(previous, status) {
            return None;
        }
        let directory = session.directory.clone();
        let record = &mut session.entries[index];
        record.info.status = status;
        if let Some(reason) = reason {
            record.info.reason = Some(reason.to_owned());
        }
        if status == WaitStatus::Detached {
            record.info.detached = Some(now);
            let _ = record.detach_tx.send(true);
        }
        if status.is_terminal() {
            record.info.settled = Some(now);
        }
        let info = record.info.clone();
        let empty = if status.is_terminal() {
            session.entries.remove(index);
            session.entries.is_empty()
        } else {
            false
        };
        if empty {
            self.sessions.remove(session_id);
        }
        Some((directory, info, previous))
    }

    pub(crate) fn snapshot(&self, session_id: &str) -> Vec<WaitInfo> {
        self.sessions
            .get(session_id)
            .map_or_else(Vec::new, |session| {
                session
                    .entries
                    .iter()
                    .filter(|record| record.info.status.is_active())
                    .map(|record| record.info.clone())
                    .collect()
            })
    }
}

struct WaitDropGuard {
    inner: Weak<Inner>,
    session_id: String,
    wait_id: WaitId,
}

impl Drop for WaitDropGuard {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let runtime = Runtime { inner };
        runtime.settle_wait(
            &self.session_id,
            &self.wait_id,
            WaitStatus::Cancelled,
            Some("dropped"),
            false,
        );
    }
}

/// Handle to one registered wait. Clones share the drop guard: the wait is
/// auto-cancelled only when the last handle (tool, watcher, settler) drops
/// while it is still active.
#[derive(Clone)]
pub(crate) struct WaitHandle {
    runtime: Runtime,
    session_id: String,
    wait_id: WaitId,
    detach: watch::Receiver<bool>,
    _guard: Arc<WaitDropGuard>,
}

impl WaitHandle {
    /// The `wait_…` id of this wait.
    pub(crate) fn id(&self) -> &WaitId {
        &self.wait_id
    }

    /// Whether a detach signal won for this wait.
    pub(crate) fn is_detached(&self) -> bool {
        *self.detach.borrow()
    }

    /// A cloned detach receiver for callers driving their own `select!`.
    #[allow(dead_code)]
    pub(crate) fn detach_receiver(&self) -> watch::Receiver<bool> {
        self.detach.clone()
    }

    /// Resolves once the wait is detached. A wait that settles terminal without
    /// detaching closes the channel; this future then stays pending instead of
    /// reporting a detach that never happened.
    pub(crate) async fn detached(&self) {
        let mut receiver = self.detach.clone();
        loop {
            let detached = *receiver.borrow_and_update();
            if detached {
                return;
            }
            if receiver.changed().await.is_err() {
                std::future::pending::<()>().await;
                return;
            }
        }
    }

    /// Atomically prevents a foreground wait from detaching while the caller
    /// runs an async cleanup step (e.g. `suppress_notification_for`) prior to
    /// calling [`Self::settle`].
    pub(crate) fn lock_foreground_for_settle(&self) -> Option<WaitStatus> {
        self.runtime
            .inner
            .waits
            .lock()
            .expect("wait manager")
            .lock_foreground_for_settle(&self.session_id, &self.wait_id)
    }

    /// Apply an allowed first-wins transition (`completed|failed|cancelled`, or
    /// `timeout`/`cancelled` from `foreground`). Returns the previous status
    /// when the transition was applied.
    pub(crate) fn settle(&self, status: WaitStatus, reason: Option<&str>) -> Option<WaitStatus> {
        self.runtime
            .settle_wait(&self.session_id, &self.wait_id, status, reason, false)
    }

    /// Apply a transition only while the wait is still `foreground`. Used by
    /// timeout/cancel paths so a detach that won makes them inert.
    pub(crate) fn settle_if_foreground(
        &self,
        status: WaitStatus,
        reason: Option<&str>,
    ) -> Option<WaitStatus> {
        self.runtime
            .settle_wait(&self.session_id, &self.wait_id, status, reason, true)
    }
}

impl Runtime {
    /// Register a wait for `session_id` and publish its initial
    /// `session.wait.updated` event.
    pub(crate) async fn register_wait(
        &self,
        session_id: &str,
        tool_call_id: String,
        kind: WaitKind,
        target_id: &str,
        can_background: bool,
        initial: WaitStatus,
    ) -> Result<WaitHandle, RuntimeError> {
        let directory = self.resolve_session_directory(session_id).await;
        let wait_id = WaitId::new();
        let info = WaitInfo {
            id: wait_id.clone(),
            session_id: session_id.to_owned(),
            tool_call_id,
            kind,
            target_id: target_id.to_owned(),
            can_background,
            status: initial,
            created: now_millis(),
            detached: None,
            settled: None,
            reason: None,
        };
        let detach = {
            let mut waits = self.inner.waits.lock().expect("wait manager");
            waits.register(session_id, &directory, info.clone())
        };
        self.publish_ephemeral(
            &directory,
            &SessionWaitUpdated {
                session_id: session_id.to_owned(),
                wait: info.clone(),
            },
        );
        self.record_wait_ledger(session_id, "wait.registered", &info)
            .await;
        Ok(WaitHandle {
            runtime: self.clone(),
            session_id: session_id.to_owned(),
            wait_id: wait_id.clone(),
            detach,
            _guard: Arc::new(WaitDropGuard {
                inner: Arc::downgrade(&self.inner),
                session_id: session_id.to_owned(),
                wait_id,
            }),
        })
    }

    /// Active waits (`foreground` and `detached`) for one session in creation
    /// order.
    #[must_use]
    pub fn waits_snapshot(&self, session_id: &str) -> Vec<WaitInfo> {
        self.inner
            .waits
            .lock()
            .expect("wait manager")
            .snapshot(session_id)
    }

    fn settle_wait(
        &self,
        session_id: &str,
        wait_id: &WaitId,
        status: WaitStatus,
        reason: Option<&str>,
        only_foreground: bool,
    ) -> Option<WaitStatus> {
        let (directory, info, previous) = {
            let mut waits = self.inner.waits.lock().expect("wait manager");
            let now = now_millis();
            waits.settle(session_id, wait_id, status, reason, now, only_foreground)?
        };
        self.publish_ephemeral(
            &directory,
            &SessionWaitUpdated {
                session_id: session_id.to_owned(),
                wait: info.clone(),
            },
        );
        let ledger_kind = if status == WaitStatus::Detached {
            Some("wait.detached")
        } else if status.is_terminal() {
            Some("wait.settled")
        } else {
            None
        };
        if let Some(kind) = ledger_kind {
            self.spawn_wait_ledger(session_id.to_owned(), kind, info);
        }
        Some(previous)
    }

    /// Detach every backgroundable foreground wait for `session_id`, preserving
    /// creation order. Returns the detached waits.
    pub(crate) fn detach_session_waits(&self, session_id: &str) -> Vec<WaitInfo> {
        let (directory, detached) = {
            let mut waits = self.inner.waits.lock().expect("wait manager");
            let now = now_millis();
            let Some((directory, detached)) = waits.detach_session(session_id, now) else {
                return Vec::new();
            };
            (directory, detached)
        };
        for wait in &detached {
            self.publish_ephemeral(
                &directory,
                &SessionWaitUpdated {
                    session_id: session_id.to_owned(),
                    wait: wait.clone(),
                },
            );
            self.spawn_wait_ledger(session_id.to_owned(), "wait.detached", wait.clone());
        }
        detached
    }
}

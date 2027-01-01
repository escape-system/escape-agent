use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;
use tokio::sync::{Notify, Semaphore, broadcast, mpsc, oneshot};

use super::super::client::AcpClientHandler;
use super::super::error::{AcpError, Result};
use super::super::process::RuntimeProcess;
use super::super::protocol::{
    Incoming, NewlineDecoder, Notification, Request, RequestId, RequestPermissionParams, Response,
    RpcErrorObject, SessionUpdateNotification, codes,
};
use super::{AUTH_BROWSER_MARKER, AUTH_STDOUT_PREFIX, SessionUpdateEvent};

const EVENT_CAPACITY: usize = 2048;
const MAX_CONCURRENT_DISPATCH: usize = 128;

#[derive(Debug)]
enum Outgoing {
    Line(Vec<u8>),
    Close,
}

#[derive(Debug)]
struct PendingRequest {
    tx: oneshot::Sender<Result<Value>>,
    session_id: Option<String>,
}

#[derive(Debug, Default)]
struct SessionActivitySlot {
    seq: AtomicU64,
    notify: Notify,
}

#[derive(Debug)]
struct Shared {
    tx: mpsc::Sender<Outgoing>,
    pending: Mutex<HashMap<RequestId, PendingRequest>>,
    next_id: AtomicI64,
    handler: Arc<dyn AcpClientHandler>,
    updates: broadcast::Sender<SessionUpdateEvent>,
    closed: AtomicBool,
    close_notified: AtomicBool,
    stderr: Mutex<Vec<u8>>,
    last_session_id: Mutex<Option<String>>,
    auth_url_tx: Option<mpsc::UnboundedSender<String>>,
    dispatch_permits: Arc<Semaphore>,
    session_activity: Mutex<HashMap<String, (usize, Arc<SessionActivitySlot>)>>,
    cancel_settle_notify: Notify,
}

struct PendingGuard<'a> {
    pending: &'a Mutex<HashMap<RequestId, PendingRequest>>,
    cancel_settle_notify: &'a Notify,
    id: RequestId,
    active: bool,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if self.active
            && let Some(removed) = lock(self.pending).remove(&self.id)
            && removed.session_id.is_some()
        {
            self.cancel_settle_notify.notify_waiters();
        }
    }
}

struct SessionActivityGuard<'a> {
    map: &'a Mutex<HashMap<String, (usize, Arc<SessionActivitySlot>)>>,
    session_id: String,
}

impl Drop for SessionActivityGuard<'_> {
    fn drop(&mut self) {
        let mut guard = lock(self.map);
        if let Some((count, _)) = guard.get_mut(&self.session_id) {
            if *count <= 1 {
                guard.remove(&self.session_id);
            } else {
                *count -= 1;
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Shared {
    fn fail_pending(&self, make: impl Fn() -> AcpError) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        let mut notify_settled = false;
        for (_, req) in pending {
            notify_settled |= req.session_id.is_some();
            let _ = req.tx.send(Err(make()));
        }
        if notify_settled {
            self.cancel_settle_notify.notify_waiters();
        }
    }

    fn register_session_activity(
        &self,
        session_id: &str,
    ) -> (Arc<SessionActivitySlot>, SessionActivityGuard<'_>) {
        let slot = {
            let mut guard = lock(&self.session_activity);
            let entry = guard
                .entry(session_id.to_owned())
                .or_insert_with(|| (0, Arc::new(SessionActivitySlot::default())));
            entry.0 += 1;
            Arc::clone(&entry.1)
        };
        let activity_guard = SessionActivityGuard {
            map: &self.session_activity,
            session_id: session_id.to_owned(),
        };
        (slot, activity_guard)
    }

    fn note_session_activity(&self, session_id: &str) {
        let slot = lock(&self.session_activity)
            .get(session_id)
            .map(|(_, slot)| Arc::clone(slot));
        if let Some(slot) = slot {
            slot.seq.fetch_add(1, Ordering::Release);
            slot.notify.notify_waiters();
        }
    }

    fn note_unscoped_request_activity(&self) {
        let slot = {
            let guard = lock(&self.session_activity);
            (guard.len() == 1)
                .then(|| guard.values().next().map(|(_, slot)| Arc::clone(slot)))
                .flatten()
        };
        if let Some(slot) = slot {
            slot.seq.fetch_add(1, Ordering::Release);
            slot.notify.notify_waiters();
        }
    }

    async fn send(&self, message: &Incoming) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(AcpError::Closed);
        }
        let line = message.to_line()?;
        self.tx
            .send(Outgoing::Line(line))
            .await
            .map_err(|_| AcpError::Closed)
    }

    fn try_send(&self, message: &Incoming) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(AcpError::Closed);
        }
        let line = message.to_line()?;
        self.tx
            .try_send(Outgoing::Line(line))
            .map_err(|_| AcpError::Closed)
    }

    fn push_stderr(&self, chunk: &[u8]) {
        const TAIL: usize = 1_000;
        let mut tail = lock(&self.stderr);
        tail.extend_from_slice(chunk);
        let excess = tail.len().saturating_sub(TAIL);
        if excess > 0 {
            tail.drain(..excess);
        }
    }

    fn stderr_tail(&self) -> String {
        String::from_utf8_lossy(&lock(&self.stderr))
            .trim()
            .to_owned()
    }
}

/// The low-level connection: requests, notifications and event fan-out.
#[derive(Debug, Clone)]
pub struct AcpConnection {
    shared: Arc<Shared>,
}

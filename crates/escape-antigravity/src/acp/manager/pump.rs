//! Shared session update pump normalizing ACP notifications with lag recovery
//! and deterministic flush barriers.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, broadcast, mpsc, oneshot};

use super::super::normalize::normalize_session_update_in_roots;
use super::super::session::{AcpClient, SessionUpdateEvent};
use super::handler::{SharedRouterState, serialize_session_update};
use super::types::AcpManagerEvent;

/// Background task draining [`AcpClient::subscribe`] into a [`SharedRouterState`]
/// event bus with read-repair, plan normalization, and synchronous flush support.
pub(in crate::acp) struct SessionUpdatePump {
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    flush_tx: std::sync::Mutex<Option<mpsc::UnboundedSender<oneshot::Sender<()>>>>,
}

impl SessionUpdatePump {
    pub(in crate::acp) fn new() -> Self {
        Self {
            task: Mutex::new(None),
            flush_tx: std::sync::Mutex::new(None),
        }
    }

    pub(in crate::acp) async fn spawn(
        &self,
        client: &Arc<AcpClient>,
        shared: &Arc<SharedRouterState>,
    ) {
        if let Some(old) = self.task.lock().await.take() {
            old.abort();
        }
        let mut rx = client.subscribe();
        let (flush_tx, mut flush_rx) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
        *self
            .flush_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(flush_tx);
        let shared = Arc::clone(shared);
        let handle = tokio::spawn(async move {
            let mut flush_closed = false;
            loop {
                tokio::select! {
                    biased;
                    res = rx.recv() => {
                        match res {
                            Ok(event) => process_session_update(&shared, event).await,
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "ACP session update pump lagged behind broadcast channel; re-emitting pending snapshots"
                                );
                                let _ = shared.reemit_pending_snapshots(None).await;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    maybe_ack = flush_rx.recv(), if !flush_closed => {
                        if let Some(ack) = maybe_ack {
                            let mut lagged = false;
                            loop {
                                match rx.try_recv() {
                                    Ok(event) => process_session_update(&shared, event).await,
                                    Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                                        lagged = true;
                                        tracing::warn!(
                                            skipped,
                                            "ACP session update pump lagged while flushing; continuing"
                                        );
                                    }
                                    Err(
                                        broadcast::error::TryRecvError::Empty
                                        | broadcast::error::TryRecvError::Closed,
                                    ) => break,
                                }
                            }
                            if lagged {
                                let _ = shared.reemit_pending_snapshots(None).await;
                            }
                            let _ = ack.send(());
                        } else {
                            flush_closed = true;
                        }
                    }
                }
            }
        });
        *self.task.lock().await = Some(handle);
    }

    pub(in crate::acp) async fn flush(&self, timeout: Duration) {
        let tx = self
            .flush_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(tx) = tx else {
            return;
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        if tx.send(ack_tx).is_ok() {
            let _ = tokio::time::timeout(timeout, ack_rx).await;
        }
    }

    pub(in crate::acp) async fn stop(&self) {
        if let Some(handle) = self.task.lock().await.take() {
            handle.abort();
        }
        *self
            .flush_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

async fn process_session_update(shared: &Arc<SharedRouterState>, event: SessionUpdateEvent) {
    let SessionUpdateEvent { session_id, update } = event;
    if shared.is_suppressed(&session_id) {
        return;
    }
    let step_out = shared
        .plan_normalizer
        .lock()
        .await
        .process(&session_id, update);
    let Some(next) = step_out else {
        return;
    };
    let repaired = shared.read_repair.lock().await.repair(&session_id, next);
    let roots: Vec<PathBuf> = shared
        .sessions
        .read()
        .await
        .get(&session_id)
        .map(|entry| vec![entry.cwd.clone()])
        .unwrap_or_default();
    let normalized = match tokio::task::spawn_blocking(move || {
        normalize_session_update_in_roots(repaired, &roots)
    })
    .await
    {
        Ok(normalized) => normalized,
        Err(error) => {
            tracing::warn!(session_id, %error, "blocking ACP update normalization failed");
            return;
        }
    };
    if let Some(val) = serialize_session_update(&normalized) {
        shared.emit(AcpManagerEvent::SessionUpdate {
            session_id,
            update: val,
        });
    }
}

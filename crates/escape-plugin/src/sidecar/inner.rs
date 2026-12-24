//! Request correlation: request id allocation, the pending map, and response deadlines.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::oneshot;
use tracing::warn;

use super::protocol::{self, Exchange};
use super::register::millis;
use super::{Inner, SidecarStatus};
use crate::rpc::RpcError;

impl Inner {
    pub(super) fn try_send_outbound(&self, frame: String) {
        if let Err(error) = protocol::check_frame_size(&frame) {
            warn!(
                target: "escape_plugin::sidecar",
                %error,
                "dropping oversized outbound sidecar frame"
            );
            return;
        }
        if let Err(error) = self.outbound.try_send(frame) {
            warn!(
                target: "escape_plugin::sidecar",
                %error,
                "dropping outbound sidecar frame"
            );
        }
    }

    pub(super) async fn send_outbound(
        &self,
        frame: String,
        timeout: Duration,
    ) -> Result<(), RpcError> {
        protocol::check_frame_size(&frame).map_err(|error| RpcError::InvalidInput {
            message: error.message,
        })?;
        match tokio::time::timeout(timeout, self.outbound.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(RpcError::Unavailable {
                message: "sidecar output closed".to_string(),
            }),
            Err(_) => Err(RpcError::Timeout {
                method: "outbound".to_string(),
                timeout_ms: millis(timeout),
            }),
        }
    }

    pub(super) async fn send_request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Exchange, RpcError> {
        match &*self.status.lock() {
            SidecarStatus::Failed(reason) => {
                return Err(RpcError::Unavailable {
                    message: reason.clone(),
                });
            }
            SidecarStatus::Stopped => {
                return Err(RpcError::Unavailable {
                    message: "sidecar stopped".to_string(),
                });
            }
            SidecarStatus::Starting | SidecarStatus::Ready => {}
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = protocol::request_frame(id, method, params.as_ref()).map_err(|error| {
            RpcError::InvalidInput {
                message: error.message,
            }
        })?;
        let (sender, mut receiver) = oneshot::channel();
        self.pending.lock().insert(id, sender);
        let deadline = tokio::time::Instant::now() + timeout;
        let enqueue = tokio::time::timeout_at(deadline, async {
            tokio::select! {
                result = self.outbound.send(frame) => {
                    if result.is_err() {
                        Some(Err(RpcError::Unavailable {
                            message: "sidecar output closed".to_string(),
                        }))
                    } else {
                        None
                    }
                }
                outcome = &mut receiver => Some(outcome.unwrap_or_else(|_| {
                    Err(RpcError::Unavailable {
                        message: "sidecar closed the request".to_string(),
                    })
                })),
            }
        })
        .await;
        match enqueue {
            Ok(None) => {}
            Ok(Some(outcome)) => {
                self.pending.lock().remove(&id);
                return outcome;
            }
            Err(_) => {
                self.pending.lock().remove(&id);
                return Err(RpcError::Timeout {
                    method: method.to_string(),
                    timeout_ms: millis(timeout),
                });
            }
        }
        match tokio::time::timeout_at(deadline, receiver).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) => {
                self.pending.lock().remove(&id);
                Err(RpcError::Unavailable {
                    message: "sidecar closed the request".to_string(),
                })
            }
            Err(_) => {
                self.pending.lock().remove(&id);
                Err(RpcError::Timeout {
                    method: method.to_string(),
                    timeout_ms: millis(timeout),
                })
            }
        }
    }
}

#[cfg(test)]
pub(super) fn test_inner(
    config: super::SidecarConfig,
    host: Option<std::sync::Arc<dyn super::HostServices>>,
) -> (std::sync::Arc<Inner>, tokio::sync::mpsc::Receiver<String>) {
    let (outbound, outbound_rx) = tokio::sync::mpsc::channel(super::OUTBOUND_QUEUE_CAPACITY);
    let inner = std::sync::Arc::new(Inner {
        config,
        command: "test".to_string(),
        status: parking_lot::Mutex::new(SidecarStatus::Ready),
        next_id: std::sync::atomic::AtomicU64::new(0),
        pending: parking_lot::Mutex::new(std::collections::HashMap::new()),
        outbound,
        callback_permits: std::sync::Arc::new(tokio::sync::Semaphore::new(
            super::MAX_CONCURRENT_CALLBACKS,
        )),
        shutting_down: std::sync::atomic::AtomicBool::new(false),
        shutdown_lock: tokio::sync::Mutex::new(()),
        child: tokio::sync::Mutex::new(None),
        plugins: parking_lot::Mutex::new(Vec::new()),
        logs: parking_lot::Mutex::new(std::collections::VecDeque::new()),
        host: parking_lot::RwLock::new(host),
        protocol_errors: std::sync::atomic::AtomicU32::new(0),
    });
    (inner, outbound_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::{OUTBOUND_QUEUE_CAPACITY, SidecarConfig};
    use serde_json::json;

    #[tokio::test]
    async fn outbound_channel_is_bounded_and_send_request_times_out_cleanly() {
        let (inner, mut rx) = test_inner(SidecarConfig::default(), None);
        for index in 0..OUTBOUND_QUEUE_CAPACITY {
            inner.outbound.try_send(index.to_string()).unwrap();
        }
        assert!(matches!(
            inner.outbound.try_send("overflow".to_string()),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_))
        ));
        inner.try_send_outbound("dropped".to_string());

        let error = inner
            .send_request("hook", None, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(error, RpcError::Timeout { .. }), "{error:?}");
        assert!(inner.pending.lock().is_empty());

        let mut drained = 0;
        while rx.try_recv().is_ok() {
            drained += 1;
        }
        assert_eq!(drained, OUTBOUND_QUEUE_CAPACITY);
    }

    #[tokio::test]
    async fn oversized_request_returns_error_without_pending_or_queued_frame() {
        let (inner, mut rx) = test_inner(SidecarConfig::default(), None);
        let error = inner
            .send_request(
                "hook",
                Some(json!({ "blob": "x".repeat(protocol::MAX_FRAME_BYTES) })),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, RpcError::InvalidInput { .. }), "{error:?}");
        assert!(inner.pending.lock().is_empty());
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}

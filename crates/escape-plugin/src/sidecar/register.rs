//! Sidecar notifications, registration, callbacks, and RPC error mapping.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tracing::{debug, info, warn};

use super::protocol::{self, CallbackParams, Incoming, LogParams, RegisterParams, UpdateParams};
use super::{Inner, MAX_CONCURRENT_CALLBACKS, SidecarLog, SidecarPlugin};
use crate::domain::Domain;
use crate::hook::Hook;
use crate::info::{PluginFeatures, PluginSource, PluginState};
use crate::rpc::{RpcError, RpcErrorObject};

pub(super) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn rpc_error_from_object(error: RpcErrorObject, method: &str) -> RpcError {
    match error.code {
        -32601 => RpcError::MethodNotFound {
            namespace: String::new(),
            method: method.to_string(),
        },
        -32602 => RpcError::InvalidInput {
            message: error.message,
        },
        _ => RpcError::Failed {
            message: error.message,
            data: error.data,
        },
    }
}

pub(super) fn handle_incoming(inner: &Arc<Inner>, incoming: Incoming) {
    match incoming {
        Incoming::Response { id, outcome } => {
            if let Some(sender) = inner.pending.lock().remove(&id) {
                let _ = sender.send(Ok(outcome));
            } else {
                debug!(target: "escape_plugin::sidecar", id, "response for unknown request");
            }
        }
        Incoming::Notification { method, params } => match method.as_str() {
            protocol::NOTIFY_REGISTER => handle_register(inner, params),
            protocol::NOTIFY_UPDATE => handle_update(inner, params),
            protocol::NOTIFY_LOG => handle_log(inner, params),
            other => {
                debug!(target: "escape_plugin::sidecar", method = other, "unknown notification");
            }
        },
        Incoming::Request { id, method, params } => {
            if method == protocol::METHOD_CALLBACK {
                spawn_callback(inner, id, params);
            } else {
                let error = RpcError::MethodNotFound {
                    namespace: "host".to_string(),
                    method,
                }
                .to_object();
                try_send_error_response(inner, id, &error);
            }
        }
    }
}

fn handle_register(inner: &Arc<Inner>, params: Value) {
    let parsed: RegisterParams = match serde_json::from_value(params) {
        Ok(parsed) => parsed,
        Err(error) => {
            inner.protocol_error(&format!("invalid register params: {error}"));
            return;
        }
    };
    let features = parsed.features.unwrap_or_else(PluginFeatures::server);
    let source = parsed.source.unwrap_or_else(|| PluginSource::Package {
        target: parsed.id.clone(),
        version: None,
        outdated: None,
        updating: None,
    });
    let mut state = PluginState::Active;
    let mut hooks = Vec::new();
    for name in &parsed.hooks {
        match name.parse::<Hook>() {
            Ok(hook) => hooks.push(hook),
            Err(_) => state = PluginState::failed(format!("unsupported feature: {name}")),
        }
    }
    let mut transforms = Vec::new();
    for name in &parsed.transforms {
        match name.parse::<Domain>() {
            Ok(domain) => transforms.push(domain),
            Err(_) => state = PluginState::failed(format!("unsupported feature: {name}")),
        }
    }
    let mut plugins = inner.plugins.lock();
    if plugins.iter().any(|plugin| plugin.id == parsed.id) {
        state = PluginState::failed("duplicate id");
    }
    plugins.push(SidecarPlugin {
        id: parsed.id,
        features,
        hooks,
        transforms,
        state,
        source,
    });
}

fn handle_update(inner: &Arc<Inner>, params: Value) {
    let parsed: UpdateParams = match serde_json::from_value(params) {
        Ok(parsed) => parsed,
        Err(error) => {
            inner.protocol_error(&format!("invalid update params: {error}"));
            return;
        }
    };
    let mut plugins = inner.plugins.lock();
    if let Some(plugin) = plugins.iter_mut().find(|plugin| plugin.id == parsed.id) {
        plugin.state = parsed.state;
    } else {
        debug!(
            target: "escape_plugin::sidecar",
            id = %parsed.id,
            "update for unknown plugin"
        );
    }
}

fn handle_log(inner: &Arc<Inner>, params: Value) {
    let parsed: LogParams = match serde_json::from_value(params) {
        Ok(parsed) => parsed,
        Err(error) => {
            inner.protocol_error(&format!("invalid log params: {error}"));
            return;
        }
    };
    match parsed.level.as_str() {
        "debug" => {
            debug!(target: "escape_plugin::sidecar", plugin = parsed.plugin.as_deref().unwrap_or(""), "{}", parsed.message);
        }
        "warn" => {
            warn!(target: "escape_plugin::sidecar", plugin = parsed.plugin.as_deref().unwrap_or(""), "{}", parsed.message);
        }
        "error" => {
            warn!(target: "escape_plugin::sidecar", plugin = parsed.plugin.as_deref().unwrap_or(""), level = "error", "{}", parsed.message);
        }
        _ => {
            info!(target: "escape_plugin::sidecar", plugin = parsed.plugin.as_deref().unwrap_or(""), "{}", parsed.message);
        }
    }
    inner.push_log(SidecarLog {
        level: parsed.level,
        message: parsed.message,
        plugin: parsed.plugin,
    });
}

fn try_send_error_response(inner: &Inner, id: Value, error: &RpcErrorObject) {
    match protocol::encode_outgoing_value(&protocol::error_response(id, error)) {
        Ok(encoded) => inner.try_send_outbound(encoded),
        Err(encode_error) => warn!(
            target: "escape_plugin::sidecar",
            %encode_error,
            "dropping outbound error response"
        ),
    }
}

async fn send_callback_response(inner: &Inner, id: Value, response: Result<Value, RpcError>) {
    let frame = match response {
        Ok(value) => protocol::ok_response(id.clone(), value),
        Err(error) => protocol::error_response(id.clone(), &error.to_object()),
    };
    let encoded = match protocol::encode_outgoing_value(&frame) {
        Ok(encoded) => encoded,
        Err(error) => {
            warn!(
                target: "escape_plugin::sidecar",
                %error,
                "callback response frame rejected"
            );
            let fallback = RpcError::Failed {
                message: error.message,
                data: None,
            }
            .to_object();
            match protocol::encode_outgoing_value(&protocol::error_response(id, &fallback)) {
                Ok(encoded) => encoded,
                Err(fallback_error) => {
                    warn!(
                        target: "escape_plugin::sidecar",
                        %fallback_error,
                        "dropping oversized callback error response"
                    );
                    return;
                }
            }
        }
    };
    if let Err(error) = inner
        .send_outbound(encoded, inner.config.request_timeout)
        .await
    {
        warn!(
            target: "escape_plugin::sidecar",
            %error,
            "failed to send callback response"
        );
    }
}

fn spawn_callback(inner: &Arc<Inner>, id: Value, params: Value) {
    let Ok(permit) = Arc::clone(&inner.callback_permits).try_acquire_owned() else {
        warn!(
            target: "escape_plugin::sidecar",
            limit = MAX_CONCURRENT_CALLBACKS,
            "rejecting callback because concurrency limit was reached"
        );
        let error = RpcError::Unavailable {
            message: format!("too many concurrent callbacks (limit {MAX_CONCURRENT_CALLBACKS})"),
        }
        .to_object();
        try_send_error_response(inner, id, &error);
        return;
    };
    let inner = Arc::clone(inner);
    tokio::spawn(async move {
        let _permit = permit;
        let parsed: CallbackParams = match serde_json::from_value(params) {
            Ok(parsed) => parsed,
            Err(error) => {
                send_callback_response(
                    &inner,
                    id,
                    Err(RpcError::InvalidInput {
                        message: format!("invalid callback params: {error}"),
                    }),
                )
                .await;
                return;
            }
        };
        let host = inner.host.read().clone();
        let response = match host {
            None => Err(RpcError::Unavailable {
                message: "no host service registered".to_string(),
            }),
            Some(host) => {
                let deadline = inner.config.request_timeout;
                match tokio::time::timeout(
                    deadline,
                    host.callback(&parsed.request_id, &parsed.method, &parsed.args),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(RpcError::Timeout {
                        method: parsed.method.clone(),
                        timeout_ms: millis(deadline),
                    }),
                }
            }
        };
        send_callback_response(&inner, id, response).await;
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use async_trait::async_trait;
    use serde_json::json;
    use tokio::sync::watch;

    use super::*;
    use crate::sidecar::inner::test_inner;
    use crate::sidecar::{HostServices, SidecarConfig};

    struct BlockingHost {
        active: AtomicUsize,
        max_active: AtomicUsize,
        release: watch::Sender<bool>,
    }

    impl BlockingHost {
        fn new() -> Self {
            let (release, _) = watch::channel(false);
            Self {
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
                release,
            }
        }
    }

    #[async_trait]
    impl HostServices for BlockingHost {
        async fn callback(
            &self,
            _request_id: &str,
            _method: &str,
            _args: &Value,
        ) -> Result<Value, RpcError> {
            let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(current, Ordering::SeqCst);
            let mut released = self.release.subscribe();
            let _ = released.wait_for(|&go| go).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!({ "ok": true }))
        }
    }

    #[tokio::test]
    async fn callback_concurrency_is_capped_and_rejects_excess() {
        let host = Arc::new(BlockingHost::new());
        let (inner, mut rx) = test_inner(
            SidecarConfig::default().with_timeouts(Duration::from_secs(5), Duration::from_secs(5)),
            Some(host.clone()),
        );
        let excess = 10usize;
        for index in 0..(MAX_CONCURRENT_CALLBACKS + excess) {
            handle_incoming(
                &inner,
                Incoming::Request {
                    id: json!(index),
                    method: protocol::METHOD_CALLBACK.to_string(),
                    params: json!({
                        "requestId": format!("r-{index}"),
                        "method": "session.read",
                        "args": {}
                    }),
                },
            );
        }

        let started = Instant::now();
        while host.active.load(Ordering::SeqCst) < MAX_CONCURRENT_CALLBACKS {
            assert!(started.elapsed() < Duration::from_secs(2));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;

        assert_eq!(
            host.max_active.load(Ordering::SeqCst),
            MAX_CONCURRENT_CALLBACKS
        );
        assert_eq!(inner.callback_permits.available_permits(), 0);

        let mut rejected = 0usize;
        while let Ok(frame) = rx.try_recv() {
            let parsed: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(parsed["error"]["code"], -32002);
            assert!(
                parsed["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("too many concurrent callbacks")
            );
            rejected += 1;
        }
        assert_eq!(rejected, excess);

        host.release.send_replace(true);
        let mut completed = 0usize;
        while completed < MAX_CONCURRENT_CALLBACKS {
            let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let parsed: Value = serde_json::from_str(&frame).unwrap();
            assert_eq!(parsed["result"], json!({ "ok": true }));
            completed += 1;
        }
        let started = Instant::now();
        while inner.callback_permits.available_permits() < MAX_CONCURRENT_CALLBACKS {
            assert!(started.elapsed() < Duration::from_secs(2));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

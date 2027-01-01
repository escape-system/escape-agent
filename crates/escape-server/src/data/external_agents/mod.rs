//! Unified control-plane layer for ALL external subscription-backed runtime agents
//! (`antigravity-acp`, `claude-acp`, `codex-acp`, `gemini-cli`, `copilot-acp`,
//! `kiro-acp`, `goose-acp`, and any registered ACP v1 runtime).
//!
//! Every runtime agent flows through:
//! `ExternalAgentDriver` -> `ExternalAgentHub` -> `UnifiedHarnessTurnHook`
//! -> `escape_runtime::HarnessRegistry` -> `escape_types::canonical_tool`.

mod lifecycle_routes;
mod routes;
mod turn_hook;

pub use routes::routes;
pub use turn_hook::UnifiedHarnessTurnHook;

use std::sync::Arc;

use escape_antigravity::acp::{
    AcpError, AcpManagerEvent, ExternalAgentDriver, ExternalAgentLifecycleEvent,
    ExternalAgentLifecycleManager,
};
use escape_types::{
    ANTIGRAVITY_ACP_PROVIDER_ID, ApiError, EventEnvelope, EventLocation, acp_events,
    external_agent_events,
};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::AppState;
use crate::error::ErrorResponse;

/// Spawns one bus bridge task per registered driver in [`AppState::external_agents`].
///
/// Events emitted by `antigravity-acp` retain their exact `antigravity.acp.*` wire
/// names; other external agents emit `external_agent.*` tagged with `agentID` and
/// `providerID`.
pub fn spawn_bus_bridge(state: &AppState) -> Option<JoinHandle<()>> {
    let drivers = state.external_agents().all();
    if drivers.is_empty() {
        return state.antigravity_acp().cloned().map(|acp| {
            let driver: Arc<dyn ExternalAgentDriver> =
                Arc::new(escape_antigravity::acp::AntigravityDriver::new(acp));
            spawn_driver_bus_bridge(
                driver,
                state.bus().clone(),
                state.directory().to_string_lossy().into_owned(),
            )
        });
    }
    let bus = state.bus().clone();
    let directory = state.directory().to_string_lossy().into_owned();
    let lifecycle = state.external_agents().lifecycle();
    Some(tokio::spawn(async move {
        let mut handles = Vec::with_capacity(drivers.len() + usize::from(lifecycle.is_some()));
        for driver in drivers {
            handles.push(spawn_driver_bus_bridge(
                driver,
                bus.clone(),
                directory.clone(),
            ));
        }
        if let Some(lc) = lifecycle {
            handles.push(spawn_lifecycle_bus_bridge(lc, bus, directory));
        }
        for handle in handles {
            let _ = handle.await;
        }
    }))
}

fn spawn_lifecycle_bus_bridge(
    lifecycle: Arc<ExternalAgentLifecycleManager>,
    bus: broadcast::Sender<Arc<EventEnvelope>>,
    directory: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = lifecycle.subscribe();
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let (kind, payload) = match event {
                        ExternalAgentLifecycleEvent::InstallUpdated {
                            agent_id,
                            provider_id,
                            install,
                        } => (
                            external_agent_events::INSTALL_UPDATED,
                            json!({
                                "agentID": agent_id,
                                "providerID": provider_id,
                                "install": install,
                            }),
                        ),
                        ExternalAgentLifecycleEvent::AuthUpdated {
                            agent_id,
                            provider_id,
                            auth_flow,
                        } => (
                            external_agent_events::AUTH_UPDATED,
                            json!({
                                "agentID": agent_id,
                                "providerID": provider_id,
                                "authFlow": auth_flow,
                            }),
                        ),
                        ExternalAgentLifecycleEvent::ProfilesUpdated {
                            agent_id,
                            provider_id,
                            profiles,
                            active_profile_id,
                        } => {
                            let mut obj = serde_json::Map::new();
                            obj.insert("agentID".to_owned(), json!(agent_id));
                            obj.insert("providerID".to_owned(), json!(provider_id));
                            obj.insert("profiles".to_owned(), json!(profiles));
                            if let Some(active) = active_profile_id {
                                obj.insert("activeProfileID".to_owned(), json!(active));
                            }
                            (external_agent_events::PROFILES_UPDATED, Value::Object(obj))
                        }
                        ExternalAgentLifecycleEvent::UsageUpdated {
                            agent_id,
                            provider_id,
                            usage,
                        } => (
                            external_agent_events::USAGE_UPDATED,
                            json!({
                                "agentID": agent_id,
                                "providerID": provider_id,
                                "usage": usage,
                            }),
                        ),
                    };
                    let mut envelope = EventEnvelope::now(kind, payload);
                    envelope.location = Some(EventLocation {
                        directory: directory.clone(),
                    });
                    let _ = bus.send(Arc::new(envelope));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Spawns a background task forwarding normalized [`AcpManagerEvent`] frames for
/// a single [`ExternalAgentDriver`] onto `bus` tagged with `location.directory`.
pub fn spawn_driver_bus_bridge(
    driver: Arc<dyn ExternalAgentDriver>,
    bus: broadcast::Sender<Arc<EventEnvelope>>,
    directory: String,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = driver.subscribe();
        let agent_id = driver.id().to_owned();
        let provider_id = driver.provider_id().to_owned();
        loop {
            match rx.recv().await {
                Ok(event) => publish_driver_event_with_location(
                    &bus,
                    &agent_id,
                    &provider_id,
                    &event,
                    &directory,
                ),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        skipped,
                        "external agent bus bridge lagged; re-emitting pending asks"
                    );
                    let _ = driver.reemit_pending(None).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Projects one [`AcpManagerEvent`] for `agent_id` / `provider_id` onto the SSE bus.
pub fn publish_driver_event_with_location(
    bus: &broadcast::Sender<Arc<EventEnvelope>>,
    agent_id: &str,
    provider_id: &str,
    event: &AcpManagerEvent,
    directory: &str,
) {
    let (kind, payload) = driver_event_parts(agent_id, provider_id, event);
    let mut envelope = EventEnvelope::now(kind, payload);
    envelope.location = Some(EventLocation {
        directory: directory.to_owned(),
    });
    let _ = bus.send(Arc::new(envelope));
}

/// Maps an [`AcpManagerEvent`] to its SSE event type and JSON payload.
///
/// Preserves exact `antigravity.acp.*` wire names for `antigravity-acp`.
#[must_use]
pub fn driver_event_parts(
    agent_id: &str,
    provider_id: &str,
    event: &AcpManagerEvent,
) -> (&'static str, Value) {
    let is_antigravity = provider_id == ANTIGRAVITY_ACP_PROVIDER_ID;
    let (kind, mut payload) = match event {
        AcpManagerEvent::SessionUpdate { session_id, update } => (
            if is_antigravity {
                acp_events::SESSION_UPDATE
            } else {
                "external_agent.session_update"
            },
            json!({ "sessionID": session_id, "update": update }),
        ),
        AcpManagerEvent::PermissionRequested { request } => (
            if is_antigravity {
                acp_events::PERMISSION_REQUESTED
            } else {
                "external_agent.permission_requested"
            },
            json!({ "request": request }),
        ),
        AcpManagerEvent::PermissionResolved { request_id } => (
            if is_antigravity {
                acp_events::PERMISSION_RESOLVED
            } else {
                "external_agent.permission_resolved"
            },
            json!({ "requestID": request_id }),
        ),
        AcpManagerEvent::QuestionRequested { request } => (
            if is_antigravity {
                acp_events::QUESTION_REQUESTED
            } else {
                "external_agent.question_requested"
            },
            json!({ "request": request }),
        ),
        AcpManagerEvent::QuestionResolved { request_id } => (
            if is_antigravity {
                acp_events::QUESTION_RESOLVED
            } else {
                "external_agent.question_resolved"
            },
            json!({ "requestID": request_id }),
        ),
        AcpManagerEvent::TurnCompleted {
            session_id,
            stop_reason,
        } => (
            if is_antigravity {
                acp_events::TURN_COMPLETED
            } else {
                "external_agent.turn_completed"
            },
            json!({ "sessionID": session_id, "stopReason": stop_reason }),
        ),
        AcpManagerEvent::TurnFailed {
            session_id,
            failure,
        } => (
            if is_antigravity {
                acp_events::TURN_FAILED
            } else {
                "external_agent.turn_failed"
            },
            json!({ "sessionID": session_id, "failure": failure }),
        ),
        AcpManagerEvent::ProfileSwitched { profile_id, reason } => (
            if is_antigravity {
                acp_events::PROFILE_SWITCHED
            } else {
                "external_agent.profile_switched"
            },
            json!({ "profileID": profile_id, "reason": reason }),
        ),
        AcpManagerEvent::UsageUpdated { profile_id, report } => (
            if is_antigravity {
                acp_events::USAGE_UPDATED
            } else {
                "external_agent.usage_updated"
            },
            json!({ "profileID": profile_id, "report": report }),
        ),
    };
    if !is_antigravity && let Some(obj) = payload.as_object_mut() {
        obj.insert("agentID".to_owned(), json!(agent_id));
        obj.insert("providerID".to_owned(), json!(provider_id));
    }
    (kind, payload)
}

pub(crate) fn map_driver_error(err: &AcpError) -> ErrorResponse {
    match err {
        AcpError::InvalidParams(_) | AcpError::Json(_) => {
            ApiError::new(400, "InvalidRequestError", err.to_string())
                .with("detail", json!("invalid_params"))
                .into()
        }
        AcpError::Unsupported(cap) => ApiError::new(
            400,
            "InvalidRequestError",
            format!("External agent runtime does not support {cap}"),
        )
        .into(),
        AcpError::RuntimeNotFound(msg) => ApiError::new(409, "InvalidRequestError", msg.clone())
            .with("kind", json!("runtime_not_found"))
            .into(),
        AcpError::RuntimeTooOld { found, minimum } => ApiError::new(
            409,
            "InvalidRequestError",
            format!("External agent CLI {found} is older than required {minimum}"),
        )
        .with("kind", json!("runtime_too_old"))
        .into(),
        AcpError::AuthRequired { message } => {
            ApiError::new(401, "UnauthorizedError", message.clone()).into()
        }
        AcpError::Timeout(_) => ApiError::new(504, "ProviderError", err.to_string()).into(),
        _ => ApiError::new(502, "ProviderError", err.to_string()).into(),
    }
}

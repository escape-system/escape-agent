//! `/api/antigravity/acp/*` ToS-safe Antigravity ACP control-plane routes and
//! SSE event bus bridge.
//!
//! Exposes explicit user-triggered runtime installation/removal, OAuth & API-key
//! onboarding (`--login`, loopback callback, remote pasted code), isolated `agy usage --json`
//! quota refresh, multi-session creation/prompting/cancellation/config, and
//! interactive permission & `ask_question` replies. Optional JSON fields are
//! omitted, never `null`.

mod handlers;
pub mod mcp_bridge;
mod pool;
mod turn_hook;

pub use turn_hook::AntigravityAcpTurnHook;

use std::sync::Arc;

use axum::Router;
use axum::routing::{delete, get, post};
use escape_antigravity::acp::{AcpError, AcpManagerEvent, AntigravityAcpManager};
use escape_types::{ApiError, EventEnvelope, EventLocation};
use serde_json::json;
use tokio::sync::broadcast;

use crate::AppState;
use crate::error::ErrorResponse;

/// ToS-safe Antigravity ACP routes, merged into the protected API router.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/antigravity/acp/status", get(handlers::get_status))
        .route(
            "/api/antigravity/acp/install",
            post(handlers::install_runtime),
        )
        .route(
            "/api/antigravity/acp/uninstall",
            post(handlers::uninstall_runtime),
        )
        .route(
            "/api/antigravity/acp/auth/start",
            post(handlers::auth_start),
        )
        .route(
            "/api/antigravity/acp/auth/status",
            get(handlers::auth_status),
        )
        .route("/api/antigravity/acp/auth/code", post(handlers::auth_code))
        .route(
            "/api/antigravity/acp/auth/callback",
            post(handlers::auth_callback),
        )
        .route(
            "/api/antigravity/acp/auth/cancel",
            post(handlers::auth_cancel),
        )
        .route(
            "/api/antigravity/acp/auth/logout",
            post(handlers::auth_logout),
        )
        .route(
            "/api/antigravity/acp/usage/refresh",
            post(handlers::refresh_usage),
        )
        .route(
            "/api/antigravity/acp/sessions",
            get(handlers::list_sessions).post(handlers::new_session),
        )
        .route(
            "/api/antigravity/acp/sessions/{id}/prompt",
            post(handlers::send_prompt),
        )
        .route(
            "/api/antigravity/acp/sessions/{id}/cancel",
            post(handlers::cancel_prompt),
        )
        .route(
            "/api/antigravity/acp/sessions/{id}/config",
            post(handlers::set_session_config),
        )
        .route(
            "/api/antigravity/acp/sessions/{id}/mode",
            post(handlers::set_session_mode),
        )
        .route(
            "/api/antigravity/acp/sessions/{id}/close",
            post(handlers::close_session),
        )
        .route(
            "/api/antigravity/acp/permissions/{id}/reply",
            post(handlers::reply_permission),
        )
        .route(
            "/api/antigravity/acp/questions/{id}/reply",
            post(handlers::reply_question),
        )
        .route(
            "/api/antigravity/acp/profiles",
            get(pool::list_profiles).post(pool::add_profile),
        )
        .route(
            "/api/antigravity/acp/profiles/rotate",
            post(pool::rotate_profile),
        )
        .route(
            "/api/antigravity/acp/profiles/{id}/select",
            post(pool::select_profile),
        )
        .route(
            "/api/antigravity/acp/profiles/{id}",
            delete(pool::remove_profile),
        )
        .route("/api/experimental/mcp/tools", get(mcp_bridge::list_tools))
        .route(
            "/api/experimental/mcp/tools/call",
            post(mcp_bridge::call_tool),
        )
}

/// Spawns a background task forwarding normalized [`AcpManagerEvent`] frames onto
/// [`AppState::bus`] as standard SSE [`EventEnvelope`] notifications.
pub fn spawn_bus_bridge(state: &AppState) -> Option<tokio::task::JoinHandle<()>> {
    let acp = state.antigravity_acp()?.clone();
    let bus = state.bus().clone();
    let directory = state.directory().to_string_lossy().into_owned();
    Some(tokio::spawn(async move {
        let mut rx = acp.subscribe();
        loop {
            match rx.recv().await {
                Ok(event) => publish_acp_event_with_location(&bus, &event, &directory),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "Antigravity ACP bus bridge lagged");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }))
}

/// Projects one [`AcpManagerEvent`] onto the server SSE event bus.
pub fn publish_acp_event(bus: &broadcast::Sender<Arc<EventEnvelope>>, event: &AcpManagerEvent) {
    let (kind, payload) = acp_event_parts(event);
    let _ = bus.send(Arc::new(EventEnvelope::now(kind, payload)));
}

/// Projects one [`AcpManagerEvent`] onto the server SSE event bus tagged with
/// `location.directory`.
pub fn publish_acp_event_with_location(
    bus: &broadcast::Sender<Arc<EventEnvelope>>,
    event: &AcpManagerEvent,
    directory: &str,
) {
    let (kind, payload) = acp_event_parts(event);
    let mut envelope = EventEnvelope::now(kind, payload);
    envelope.location = Some(EventLocation {
        directory: directory.to_owned(),
    });
    let _ = bus.send(Arc::new(envelope));
}

fn acp_event_parts(event: &AcpManagerEvent) -> (&'static str, serde_json::Value) {
    match event {
        AcpManagerEvent::SessionUpdate { session_id, update } => (
            "antigravity.acp.session_update",
            json!({ "sessionID": session_id, "update": update }),
        ),
        AcpManagerEvent::PermissionRequested { request } => (
            "antigravity.acp.permission_requested",
            json!({ "request": request }),
        ),
        AcpManagerEvent::PermissionResolved { request_id } => (
            "antigravity.acp.permission_resolved",
            json!({ "requestID": request_id }),
        ),
        AcpManagerEvent::QuestionRequested { request } => (
            "antigravity.acp.question_requested",
            json!({ "request": request }),
        ),
        AcpManagerEvent::QuestionResolved { request_id } => (
            "antigravity.acp.question_resolved",
            json!({ "requestID": request_id }),
        ),
        AcpManagerEvent::TurnCompleted {
            session_id,
            stop_reason,
        } => (
            "antigravity.acp.turn_completed",
            json!({ "sessionID": session_id, "stopReason": stop_reason }),
        ),
        AcpManagerEvent::TurnFailed {
            session_id,
            failure,
        } => (
            "antigravity.acp.turn_failed",
            json!({ "sessionID": session_id, "failure": failure }),
        ),
        AcpManagerEvent::ProfileSwitched { profile_id, reason } => (
            "antigravity.acp.profile_switched",
            json!({ "profileID": profile_id, "reason": reason }),
        ),
        AcpManagerEvent::UsageUpdated { profile_id, report } => (
            "antigravity.acp.usage_updated",
            json!({ "profileID": profile_id, "report": report }),
        ),
    }
}

pub(super) fn require_acp(state: &AppState) -> Result<&Arc<AntigravityAcpManager>, ErrorResponse> {
    state.antigravity_acp().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "Antigravity ACP manager is not attached",
        ))
    })
}

pub(super) fn map_acp_error(err: &AcpError) -> ErrorResponse {
    match err {
        AcpError::InvalidParams(_) | AcpError::Json(_) => {
            ApiError::new(400, "InvalidRequestError", err.to_string())
                .with("detail", json!(msg_or_default(err, "invalid_params")))
                .into()
        }
        AcpError::Unsupported(cap) => ApiError::new(
            400,
            "InvalidRequestError",
            format!("ACP runtime does not support {cap}"),
        )
        .into(),
        AcpError::RuntimeNotFound(msg) => ApiError::new(409, "InvalidRequestError", msg.clone())
            .with("kind", json!("runtime_not_found"))
            .into(),
        AcpError::RuntimeTooOld { found, minimum } => ApiError::new(
            409,
            "InvalidRequestError",
            format!("Antigravity CLI {found} is older than required {minimum}"),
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

fn msg_or_default<'a>(err: &AcpError, fallback: &'a str) -> &'a str {
    match err {
        AcpError::InvalidParams(_) => "invalid_params",
        _ => fallback,
    }
}

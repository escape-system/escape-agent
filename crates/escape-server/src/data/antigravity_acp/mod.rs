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
use escape_antigravity::acp::{
    AcpError, AcpManagerEvent, AntigravityAcpManager, AntigravityDriver,
};
use escape_types::{ANTIGRAVITY_ACP_PROVIDER_ID, ApiError, EventEnvelope};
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
    let driver: Arc<dyn escape_antigravity::acp::ExternalAgentDriver> =
        Arc::new(AntigravityDriver::new(acp));
    Some(crate::data::external_agents::spawn_driver_bus_bridge(
        driver,
        state.bus().clone(),
        state.directory().to_string_lossy().into_owned(),
    ))
}

/// Projects one [`AcpManagerEvent`] onto the server SSE event bus.
pub fn publish_acp_event(bus: &broadcast::Sender<Arc<EventEnvelope>>, event: &AcpManagerEvent) {
    let (kind, payload) = crate::data::external_agents::driver_event_parts(
        ANTIGRAVITY_ACP_PROVIDER_ID,
        ANTIGRAVITY_ACP_PROVIDER_ID,
        event,
    );
    let _ = bus.send(Arc::new(EventEnvelope::now(kind, payload)));
}

/// Projects one [`AcpManagerEvent`] onto the server SSE event bus tagged with
/// `location.directory`.
pub fn publish_acp_event_with_location(
    bus: &broadcast::Sender<Arc<EventEnvelope>>,
    event: &AcpManagerEvent,
    directory: &str,
) {
    crate::data::external_agents::publish_driver_event_with_location(
        bus,
        ANTIGRAVITY_ACP_PROVIDER_ID,
        ANTIGRAVITY_ACP_PROVIDER_ID,
        event,
        directory,
    );
}

pub(super) fn require_acp(state: &AppState) -> Result<&Arc<AntigravityAcpManager>, ErrorResponse> {
    state.antigravity_acp().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "Antigravity ACP manager is not attached",
        ))
    })
}

pub(super) fn map_acp_error(err: &AcpError) -> ErrorResponse {
    crate::data::external_agents::map_driver_error(err)
}

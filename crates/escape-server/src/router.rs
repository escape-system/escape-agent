//! HTTP/SSE Axum router table, CORS policy, and TCP bind/serve entry points.

use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderName, Method};
use axum::middleware;
use axum::response::Response;
use axum::routing::{delete as delete_route, get, patch as patch_route, post, put};
use axum::serve::ListenerExt;
use escape_config::ConfigService;
use escape_llm::{Catalog, LlmError};
use tokio::net::{TcpListener, ToSocketAddrs};
use tower_http::compression::CompressionLayer;
use tower_http::compression::CompressionLevel;
use tower_http::compression::predicate::{NotForContentType, Predicate, SizeAbove};
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::{AppState, auth, data, routes};

/// Build the model catalog from the embedded models.dev snapshot plus the
/// merged `providers` configuration object.
pub fn catalog_from_config(config: &ConfigService) -> Result<Catalog, LlmError> {
    let base = Catalog::from_embedded_snapshot()?;
    let mut pipeline =
        escape_llm::registry::CatalogPipeline::new(escape_llm::registry::builtin_registry())
            .with_base(base)
            .with_builtins(true);
    let merged = config.merged_arc();
    if let Some(providers) = merged.get("providers") {
        pipeline = pipeline.with_user_config(providers);
    }
    pipeline.build()
}

fn compression_layer() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new()
        // `Fastest` keeps large JS/wasm assets and JSON payloads from turning a
        // request into a CPU amplifier.
        .quality(CompressionLevel::Fastest)
        .compress_when(
            SizeAbove::new(1024)
                .and(NotForContentType::SSE)
                .and(NotForContentType::IMAGES)
                .and(NotForContentType::new("font/"))
                .and(NotForContentType::new("audio/"))
                .and(NotForContentType::new("video/")),
        )
}

/// Build the full router.
#[allow(clippy::too_many_lines)] // the route table is one linear list
pub fn router(state: AppState) -> Router {
    let public = Router::new()
        .route("/auth/connect/{code}", get(routes::connect))
        // The WebSocket handshake authenticates with a single-use ticket, not
        // Basic auth, so it bypasses the protected layer like upstream.
        .route("/api/pty/{id}/connect", get(data::pty::connect))
        .route(
            "/api/experimental/persistent-pty/{id}/connect",
            get(data::pty::connect),
        );

    let protected_sse = Router::new()
        .route("/api/event", get(routes::events))
        .route("/api/session/{sid}/log", get(data::log::stream))
        .route(
            "/api/experimental/session/{sid}/log",
            get(data::log::stream),
        );

    let protected_json = Router::new()
        // Minting a pairing code hands out a session token, so it must not be
        // reachable without the password.
        .route("/api/pair", post(routes::pair))
        .route("/api/info", get(routes::info))
        .route("/api/location", get(routes::location))
        .route("/api/pty", get(data::pty::list).post(data::pty::create))
        .route(
            "/api/pty/{id}",
            get(data::pty::get)
                .put(data::pty::update)
                .delete(data::pty::remove),
        )
        .route(
            "/api/pty/{id}/connect-token",
            post(data::pty::connect_token),
        )
        .route(
            "/api/session",
            get(data::session::list).post(data::session::create),
        )
        .route("/api/session/active", get(data::session::active))
        .route(
            "/api/session/{sid}",
            get(data::session::get)
                .patch(data::session::patch)
                .delete(data::session::delete),
        )
        .route(
            "/api/session/{sid}/flags",
            get(data::session::get_flags).put(data::session::put_flags),
        )
        .route(
            "/api/session/{sid}/agent",
            post(data::session::select_agent),
        )
        .route(
            "/api/session/{sid}/model",
            post(data::session::select_model),
        )
        .route("/api/session/{sid}/move", post(data::session::move_session))
        .route(
            "/api/session/{sid}/interrupt",
            post(data::session::interrupt),
        )
        .route(
            "/api/session/{sid}/background",
            post(data::session::background),
        )
        .route("/api/session/{sid}/waits", get(data::session::waits))
        .route("/api/session/{sid}/audit", get(data::session::audit))
        .route("/api/session/{sid}/mission", get(data::session::mission))
        .route(
            "/api/session/{sid}/mission/checkpoint",
            post(data::session::mission_checkpoint),
        )
        .route("/api/session/{sid}/prompt", post(data::session::prompt))
        .route(
            "/api/session/{sid}/synthetic",
            post(data::session::synthetic),
        )
        .route("/api/session/{sid}/compact", post(data::session::compact))
        .route("/api/session/{sid}/command", post(data::session::command))
        .route(
            "/api/session/{sid}/permission",
            get(data::permission::list).post(data::permission::evaluate),
        )
        .route(
            "/api/session/{sid}/permission/{request_id}",
            get(data::permission::get),
        )
        .route(
            "/api/session/{sid}/permission/{request_id}/reply",
            post(data::permission::reply),
        )
        .route(
            "/api/experimental/session/{sid}/wait",
            post(data::session::wait),
        )
        .route("/api/permission/request", get(data::permission::pending))
        .route("/api/skill", get(data::config::skills))
        .route("/api/command", get(data::config::commands))
        .route("/api/reference", get(data::config::references))
        .route("/api/session/{sid}/message", get(data::message::list))
        .route("/api/session/{sid}/timeline", get(data::message::timeline))
        .route("/api/session/{sid}/message/{mid}", get(data::message::get))
        .route(
            "/api/experimental/message/search",
            get(data::message::search),
        )
        .route("/api/session/{sid}/inbox", get(data::inbox::list))
        .route(
            "/api/session/{sid}/inbox/{id}",
            axum::routing::patch(data::inbox::update).delete(data::inbox::delete),
        )
        .route(
            "/api/config",
            get(data::config::entries).patch(data::config_patch::patch),
        )
        .route("/api/config/state", get(data::config_patch::state))
        .route(
            "/api/config/schema",
            get(data::config_patch::schema_endpoint),
        )
        .route(
            "/api/config/raw",
            get(data::config_patch::get_raw).put(data::config_patch::put_raw),
        )
        .route("/api/config/reload", post(data::config_patch::reload))
        .route("/api/config/reset", post(data::config_patch::reset))
        .route("/api/config/history", get(data::config_patch::get_history))
        .route("/api/config/rollback", post(data::config_patch::rollback))
        .route(
            "/api/config/migrate-legacy",
            post(data::config_patch::migrate_legacy),
        )
        .route(
            "/api/config/evaluate",
            post(data::config_patch::evaluate_rule),
        )
        .route("/api/config/shell", get(data::config::shells))
        .route(
            "/api/experimental/config",
            patch_route(data::config_patch::patch),
        )
        .route("/api/agent", get(data::config::agents))
        .route("/api/agent/{id}", get(data::config::agent))
        .route("/api/model", get(data::model::models))
        .route("/api/model/default", get(data::model::default_model))
        .route("/api/model/refresh", post(data::model::refresh_models))
        .route("/api/models/registry", get(data::models_registry::registry))
        .route("/api/config/models", put(data::models_registry::put_models))
        .route(
            "/api/experimental/usage/models",
            get(data::usage_models::usage_models),
        )
        .route("/api/provider", get(data::model::providers))
        .route("/api/provider/{id}", get(data::model::provider))
        .route("/api/project", get(data::project::list))
        .route(
            "/api/project/{id}",
            axum::routing::patch(data::project::update),
        )
        .route("/api/vcs", get(data::vcs::info))
        .route("/api/vcs/base", get(data::vcs::base))
        .route("/api/vcs/status", get(data::vcs::status))
        .route("/api/vcs/summary", get(data::vcs::summary))
        .route(
            "/api/vcs/branch",
            get(data::vcs::branches)
                .post(data::vcs::branch_create)
                .delete(data::vcs::branch_delete),
        )
        .route("/api/vcs/branch/checkout", post(data::vcs::branch_checkout))
        .route("/api/vcs/diff", get(data::vcs::diff))
        .route("/api/vcs/diff/file", get(data::vcs::diff_file))
        .route("/api/vcs/init", post(data::vcs::init))
        .route("/api/vcs/stage", post(data::vcs::stage))
        .route("/api/vcs/unstage", post(data::vcs::unstage))
        .route("/api/vcs/discard", post(data::vcs::discard))
        .route("/api/vcs/hunk", post(data::vcs::hunk))
        .route("/api/vcs/commit", post(data::vcs::commit))
        .route("/api/vcs/commit/last", get(data::vcs::commit_last))
        .route("/api/vcs/commit/{oid}", get(data::vcs::commit_detail))
        .route("/api/vcs/remote", get(data::vcs::remotes))
        .route("/api/vcs/fetch", post(data::vcs::fetch))
        .route("/api/vcs/pull", post(data::vcs::pull))
        .route("/api/vcs/push", post(data::vcs::push))
        .route("/api/vcs/log", get(data::vcs::log))
        .route("/api/vcs/conflicts", get(data::vcs::conflicts))
        .route(
            "/api/vcs/conflict/resolve",
            post(data::vcs::conflict_resolve),
        )
        .route("/api/vcs/abort", post(data::vcs::abort))
        .route(
            "/api/vcs/stash",
            get(data::vcs::stash_list).post(data::vcs::stash_save),
        )
        .route(
            "/api/vcs/stash/{index}",
            delete_route(data::vcs::stash_drop),
        )
        .route("/api/vcs/stash/{index}/apply", post(data::vcs::stash_apply))
        .route("/api/vcs/stash/{index}/pop", post(data::vcs::stash_pop))
        .route("/api/vcs/stash/{index}/diff", get(data::vcs::stash_diff))
        .route("/api/vcs/blame", get(data::vcs::blame))
        .route("/api/form", get(data::lists::forms))
        .route(
            "/api/experimental/usage/limits",
            get(data::lists::usage_limits),
        )
        .route(
            "/api/websearch/provider",
            get(data::lists::websearch_providers),
        )
        .route("/api/fs/read/{*path}", get(data::fs::read))
        .route("/api/fs/list", get(data::fs::list))
        .route("/api/fs/find", get(data::fs::find))
        .route(
            "/api/experimental/boxes",
            get(data::boxes::list).post(data::boxes::write),
        )
        .route(
            "/api/experimental/boxes/{id}",
            axum::routing::delete(data::boxes::remove),
        )
        .route(
            "/api/experimental/goal",
            get(data::goal::get).post(data::goal::set),
        )
        .route(
            "/api/experimental/goal/{id}",
            axum::routing::patch(data::goal::patch),
        )
        .route("/api/experimental/goal/history", get(data::goal::history))
        .route("/api/experimental/subagent/tree", get(data::subagent::tree))
        .route(
            "/api/experimental/subagent/{sid}/message",
            post(data::subagent::message),
        )
        .merge(data::session_ext::routes())
        .merge(data::shells::routes())
        .merge(data::experimental::routes())
        .merge(data::mcp::routes())
        .merge(data::lsp::routes())
        .merge(data::plugin::routes())
        .merge(data::job::routes())
        .merge(data::job_deploy::routes())
        .merge(data::integration::routes())
        .merge(data::antigravity::routes())
        .merge(data::antigravity_acp::routes())
        .merge(data::external_agents::routes())
        .merge(data::quotas::routes())
        .merge(data::fireworks::routes())
        .merge(data::update::routes())
        .merge(data::workspace::routes())
        .merge(data::worktree::routes())
        .merge(data::observer::routes())
        .merge(data::schedule::routes())
        .merge(data::automation::routes())
        .layer(compression_layer());

    let protected = protected_sse
        .merge(protected_json)
        .layer(middleware::from_fn_with_state(state.clone(), auth::require));

    // SSE (`/api/event`, `/api/session/{sid}/log`) and public WebSocket upgrade
    // routes stay strictly outside `CompressionLayer` so streams are never
    // compressed or buffered (`docs/13-ui.md`).
    //
    // The fallback is a custom fallback, so it must live on exactly one router:
    // `axum` panics when two routers with custom fallbacks are merged. The API
    // routers below only add routes (`Router::new()` default fallback), which
    // `Router::merge` adopts without conflict.
    let statics = Router::new()
        .fallback(routes::fallback)
        .layer(compression_layer());

    let api = public.merge(protected).layer(TraceLayer::new_for_http());

    statics
        .merge(api)
        .layer(middleware::from_fn_with_state(state.clone(), inject_state))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::host_guard,
        ))
        .layer(cors(&state))
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state)
}

/// Make the state available to the request-only fallback handler.
async fn inject_state(
    State(state): State<AppState>,
    mut req: Request,
    next: middleware::Next,
) -> Response {
    req.extensions_mut().insert(state);
    next.run(req).await
}

fn cors(state: &AppState) -> CorsLayer {
    let extra = state.cors_origins().to_vec();
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            origin.to_str().is_ok_and(|origin| {
                origin.starts_with("http://localhost:")
                    || origin.starts_with("http://127.0.0.1:")
                    || origin.starts_with("http://[::1]:")
                    || origin == "escape://renderer"
                    || origin == "tauri://localhost"
                    || extra.iter().any(|allowed| allowed == origin)
            })
        }))
        .allow_methods(AllowMethods::list([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::HEAD,
            Method::OPTIONS,
        ]))
        .allow_headers(AllowHeaders::list([
            AUTHORIZATION,
            CONTENT_TYPE,
            HeaderName::from_static("x-escape-directory"),
            HeaderName::from_static("x-escape-capabilities"),
            HeaderName::from_static("x-escape-ticket"),
            HeaderName::from_static("x-escape-path"),
        ]))
        .allow_credentials(true)
        .max_age(Duration::from_secs(86_400))
}

/// Bind a TCP listener.
pub async fn bind(address: impl ToSocketAddrs) -> std::io::Result<TcpListener> {
    TcpListener::bind(address).await
}

/// Serve until the process is stopped, disabling Nagle's algorithm so small
/// SSE deltas and API responses flush immediately.
pub async fn serve(listener: TcpListener, state: AppState) -> std::io::Result<()> {
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    axum::serve(listener, router(state)).await
}

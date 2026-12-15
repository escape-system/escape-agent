//! HTTP/SSE server for opencode-rust.
//!
//! Phase 0 slice: info, location, pairing, auth, SSE connect/heartbeat and the
//! static fallback. The full route table is defined in `docs/02-protocol.md`.

pub mod auth;
pub mod bus;
pub mod data;
pub mod error;
pub mod observer_host;
pub mod pairing;
pub mod permission;
pub mod router;
pub mod routes;

pub use router::{bind, catalog_from_config, router, serve};
pub mod session_token;
pub mod static_files;

pub use bus::BusSink;
pub use permission::PermissionBroker;

use axum::http::{HeaderMap, Method};
use axum::response::Response;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oc_antigravity::AntigravityService;
use oc_antigravity::acp::AntigravityAcpManager;
use oc_config::ConfigService;
use oc_jobs::JobService;
use oc_llm::{Catalog, CatalogCell, SharedLlmClient};
use oc_lsp::LspSupervisor;
use oc_observer::ObserverEngine;
use oc_plugin::PluginRegistry;
use oc_pty::PtyManager;
use oc_runtime::Runtime;
use oc_store::Store;
use oc_types::{EventEnvelope, ServerInfo};

use tokio::sync::RwLock;
use tokio::sync::broadcast;

use crate::data::mcp::McpManager;
use crate::data::pty::TicketStore;
use crate::pairing::PairingStore;

const BUS_CAPACITY: usize = 4096;

/// Shared server state. Cheap to clone; all heavy fields are `Arc`.
#[derive(Clone)]
pub struct AppState {
    info: ServerInfo,
    password: Option<Arc<str>>,
    mcp_bridge_token: Arc<str>,
    pairing: Arc<PairingStore>,
    bus: broadcast::Sender<Arc<EventEnvelope>>,
    directory: Arc<PathBuf>,
    web_dist: Option<Arc<PathBuf>>,
    port: u16,
    allowed_hosts: Arc<auth::AllowedHosts>,
    cors_origins: Arc<Vec<String>>,
    store: Option<Arc<Store>>,
    config: Option<Arc<ConfigService>>,
    catalog: Option<Arc<CatalogCell>>,
    runtime: Option<Arc<Runtime>>,
    observer: Option<Arc<ObserverEngine>>,
    permissions: Option<Arc<PermissionBroker>>,
    pty: Option<Arc<PtyManager>>,
    mcp: Option<Arc<McpManager>>,
    lsp: Option<Arc<LspSupervisor>>,
    plugins: Option<Arc<PluginRegistry>>,
    jobs: Option<Arc<JobService>>,
    antigravity: Option<Arc<AntigravityService>>,
    antigravity_acp: Option<Arc<AntigravityAcpManager>>,
    llm: Option<Arc<SharedLlmClient>>,
    quota_cache: Arc<RwLock<data::quotas::QuotaCache>>,
    static_cache: Arc<static_files::StaticCache>,
    location_cache: Arc<data::location::LocationCache>,
    model_cache: Arc<data::model::ModelCache>,
    tickets: Arc<TicketStore>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("info", &self.info)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("directory", &self.directory)
            .field("pty", &self.pty)
            .finish_non_exhaustive()
    }
}

impl AppState {
    #[must_use]
    pub fn new(info: ServerInfo, password: Option<String>, directory: PathBuf) -> Self {
        let (bus, _) = broadcast::channel(BUS_CAPACITY);
        let web_dist = std::env::var_os("OC_WEB_DIST")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .or_else(|| {
                let candidate = std::env::current_dir().ok()?.join("web").join("dist");
                candidate.is_dir().then_some(candidate)
            });
        let allowed_hosts = auth::AllowedHosts::from_bind_hostname(info.hostname.as_deref());
        let mcp_bridge_token: Arc<str> = Arc::from(format!(
            "{}{}",
            oc_types::EventId::new().as_str(),
            oc_types::MessageId::new().as_str()
        ));
        Self {
            info,
            // Empty means "no authentication", matching upstream `required()`.
            password: password
                .filter(|password| !password.is_empty())
                .map(Arc::from),
            mcp_bridge_token,
            pairing: Arc::new(PairingStore::new()),
            bus,
            directory: Arc::new(directory),
            web_dist: web_dist.map(Arc::new),
            port: 0,
            allowed_hosts: Arc::new(allowed_hosts),
            cors_origins: Arc::new(Vec::new()),
            store: None,
            config: None,
            catalog: None,
            runtime: None,
            observer: None,
            permissions: None,
            pty: None,
            mcp: None,
            lsp: None,
            plugins: None,
            jobs: None,
            antigravity: None,
            antigravity_acp: None,
            llm: None,
            quota_cache: data::quotas::new_quota_cache(),
            static_cache: Arc::new(static_files::StaticCache::default()),
            location_cache: Arc::new(data::location::LocationCache::default()),
            model_cache: Arc::new(data::model::ModelCache::default()),
            tickets: Arc::new(TicketStore::new()),
        }
    }

    /// Additional allowed CORS origins (exact match), beyond loopback.
    #[must_use]
    pub fn with_cors_origins(mut self, origins: Vec<String>) -> Self {
        self.cors_origins = Arc::new(origins);
        self
    }

    #[must_use]
    pub fn cors_origins(&self) -> &[String] {
        &self.cors_origins
    }

    /// Set the bound port (used in the session cookie name).
    #[must_use]
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Host names accepted in the `Host` header (loopback plus the bind name).
    #[must_use]
    pub fn allowed_hosts(&self) -> &auth::AllowedHosts {
        &self.allowed_hosts
    }

    /// Attach the persistence layer used by the data routes.
    #[must_use]
    pub fn with_store(mut self, store: Arc<Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// Attach the configuration snapshot used by the data routes.
    #[must_use]
    pub fn with_config(mut self, config: Arc<ConfigService>) -> Self {
        self.config = Some(config);
        self
    }

    /// Attach the model catalog used by the model/provider routes.
    ///
    /// Build it once at startup with [`catalog_from_config`]; re-parsing the
    /// embedded snapshot per request would be wasteful. This wraps a fixed
    /// catalog for tests; a live refresh needs [`Self::with_catalog_cell`].
    #[must_use]
    pub fn with_catalog(mut self, catalog: Arc<Catalog>) -> Self {
        self.catalog = Some(Arc::new(CatalogCell::from_arc(catalog)));
        self
    }

    /// Attach the swappable catalog handle shared with the runtime.
    ///
    /// One cell is the single source of truth: a refresh replaces it in place,
    /// so the picker and the turn loop cannot disagree about which models exist.
    #[must_use]
    pub fn with_catalog_cell(mut self, catalog: Arc<CatalogCell>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    #[must_use]
    pub fn store(&self) -> Option<&Arc<Store>> {
        self.store.as_ref()
    }

    #[must_use]
    pub fn config(&self) -> Option<&Arc<ConfigService>> {
        self.config.as_ref()
    }

    /// The catalog generation to use for this request.
    ///
    /// A live refresh swaps the cell, so the returned `Arc` pins one generation
    /// for the whole request instead of mixing two.
    #[must_use]
    pub fn catalog(&self) -> Option<Arc<Catalog>> {
        self.catalog.as_ref().map(|cell| cell.current())
    }

    /// The swappable catalog handle, for the background refresh task.
    #[must_use]
    pub fn catalog_cell(&self) -> Option<&Arc<CatalogCell>> {
        self.catalog.as_ref()
    }

    /// Attach the session runtime. Handlers only admit input and signal it;
    /// model execution always happens inside the runtime.
    #[must_use]
    pub fn with_runtime(mut self, runtime: Arc<Runtime>) -> Self {
        self.runtime = Some(runtime);
        self
    }

    #[must_use]
    pub fn runtime(&self) -> Option<&Arc<Runtime>> {
        self.runtime.as_ref()
    }

    /// Model health owned by the runtime, when a runtime is attached.
    ///
    /// The runtime is the only writer (a failed turn marks its model), so the
    /// registry reads this instead of keeping a second map that could disagree.
    #[must_use]
    pub fn model_health(&self) -> Option<Arc<oc_llm::ModelHealth>> {
        self.runtime()
            .map(|runtime| Arc::clone(runtime.model_health()))
    }

    /// Per-credential rotation state owned by the runtime, when one is attached.
    ///
    /// Same ownership rule as [`AppState::model_health`]: the runtime is the
    /// only writer (a provider call marks the key that failed), so the quota and
    /// registry routes read this table instead of keeping a second one that
    /// could disagree. `None` means no runtime, which is also "no key is
    /// cooling down".
    #[must_use]
    pub fn key_pool(&self) -> Option<Arc<oc_llm::KeyPool>> {
        self.runtime().map(|runtime| Arc::clone(runtime.key_pool()))
    }

    /// Attach the observer engine used by the experimental audit routes.
    ///
    /// CLI wiring: `state.with_observer_engine(Arc::clone(&handle.engine))`
    /// where `handle` is the [`observer_host::ObserverHandle`].
    #[must_use]
    pub fn with_observer_engine(mut self, observer: Arc<ObserverEngine>) -> Self {
        self.observer = Some(observer);
        self
    }

    #[must_use]
    pub fn observer(&self) -> Option<&Arc<ObserverEngine>> {
        self.observer.as_ref()
    }

    /// Attach the broker the runtime uses to resolve `ask` permissions.
    #[must_use]
    pub fn with_permissions(mut self, broker: Arc<PermissionBroker>) -> Self {
        self.permissions = Some(broker);
        self
    }

    #[must_use]
    pub fn permissions(&self) -> Option<&Arc<PermissionBroker>> {
        self.permissions.as_ref()
    }

    /// Attach the in-process PTY manager serving `/api/pty`.
    #[must_use]
    pub fn with_pty(mut self, pty: Arc<PtyManager>) -> Self {
        self.pty = Some(pty);
        self
    }

    #[must_use]
    pub fn pty(&self) -> Option<&Arc<PtyManager>> {
        self.pty.as_ref()
    }

    /// Attach the MCP manager serving `/api/mcp`.
    ///
    /// CLI wiring:
    /// `state.with_mcp(Arc::new(McpManager::from_config(services.config.as_ref(), &directory)?))`.
    /// Nothing connects until `POST /api/experimental/mcp/:server/connect`.
    #[must_use]
    pub fn with_mcp(mut self, manager: Arc<McpManager>) -> Self {
        self.mcp = Some(manager);
        self
    }

    #[must_use]
    pub fn mcp(&self) -> Option<&Arc<McpManager>> {
        self.mcp.as_ref()
    }

    /// Attach the LSP supervisor serving `/api/lsp`.
    ///
    /// CLI wiring:
    /// `state.with_lsp(Arc::new(LspSupervisor::new(LspConfig::from_config(services.config.merged()), directory.clone())))`,
    /// or `LspSupervisor::with_options(...)` for custom tuning. Servers spawn
    /// lazily on file use; the status route never forces a spawn.
    ///
    /// The supervisor's event stream is bridged onto the SSE bus here. The task
    /// holds only the broadcast receiver, so it ends when the last supervisor
    /// handle is dropped.
    #[must_use]
    pub fn with_lsp(mut self, supervisor: Arc<LspSupervisor>) -> Self {
        crate::data::lsp::bridge_events(&supervisor, &self.bus);
        self.lsp = Some(supervisor);
        self
    }

    #[must_use]
    pub fn lsp(&self) -> Option<&Arc<LspSupervisor>> {
        self.lsp.as_ref()
    }

    /// Attach the native plugin registry serving `/api/plugin`.
    ///
    /// CLI wiring: register built-ins on `PluginRegistry::new()` first, then
    /// `state.with_plugins(Arc::new(registry))`. The JS sidecar is not started
    /// by the server.
    #[must_use]
    pub fn with_plugins(mut self, registry: Arc<PluginRegistry>) -> Self {
        self.plugins = Some(registry);
        self
    }

    #[must_use]
    pub fn plugins(&self) -> Option<&Arc<PluginRegistry>> {
        self.plugins.as_ref()
    }

    /// Attach the conveyor job service serving `/api/job/*`,
    /// `/api/experimental/lane*`, and the conveyor-aware shell tool.
    #[must_use]
    pub fn with_jobs(mut self, jobs: Arc<JobService>) -> Self {
        self.jobs = Some(jobs);
        self
    }

    #[must_use]
    pub fn jobs(&self) -> Option<&Arc<JobService>> {
        self.jobs.as_ref()
    }

    /// Compat alias for [`Self::with_jobs`].
    #[must_use]
    pub fn with_lanes(self, jobs: Arc<JobService>) -> Self {
        self.with_jobs(jobs)
    }

    /// Compat alias for [`Self::jobs`].
    #[must_use]
    pub fn lanes(&self) -> Option<&Arc<JobService>> {
        self.jobs()
    }

    /// Attach the native Google Antigravity OAuth, account pool, and quota service.
    #[must_use]
    pub fn with_antigravity(mut self, antigravity: Arc<AntigravityService>) -> Self {
        self.antigravity = Some(antigravity);
        self
    }

    #[must_use]
    pub fn antigravity(&self) -> Option<&Arc<AntigravityService>> {
        self.antigravity.as_ref()
    }

    /// Attach the ToS-safe Antigravity ACP control-plane manager (`agy acp`).
    #[must_use]
    pub fn with_antigravity_acp(mut self, antigravity_acp: Arc<AntigravityAcpManager>) -> Self {
        self.antigravity_acp = Some(antigravity_acp);
        self
    }

    #[must_use]
    pub fn antigravity_acp(&self) -> Option<&Arc<AntigravityAcpManager>> {
        self.antigravity_acp.as_ref()
    }

    /// Attach the shared LLM client so HTTP rate-limit headers and connection pools
    /// can be queried by control-plane routes.
    #[must_use]
    pub fn with_llm(mut self, llm: Arc<SharedLlmClient>) -> Self {
        self.llm = Some(llm);
        self
    }

    #[must_use]
    pub fn llm(&self) -> Option<&Arc<SharedLlmClient>> {
        self.llm.as_ref()
    }

    #[must_use]
    pub(crate) fn quota_cache(&self) -> &Arc<RwLock<data::quotas::QuotaCache>> {
        &self.quota_cache
    }

    pub(crate) fn static_cache(&self) -> &static_files::StaticCache {
        &self.static_cache
    }

    pub(crate) fn location_cache(&self) -> &data::location::LocationCache {
        &self.location_cache
    }

    pub(crate) fn model_cache(&self) -> &data::model::ModelCache {
        &self.model_cache
    }

    /// Short-lived single-use WebSocket tickets.
    pub(crate) fn tickets(&self) -> &TicketStore {
        &self.tickets
    }

    /// Override the web build directory (used by tests and `--web-dist`).
    #[must_use]
    pub fn with_web_dist(mut self, path: impl Into<PathBuf>) -> Self {
        self.web_dist = Some(Arc::new(path.into()));
        self
    }

    /// Clear any environment-discovered web build directory (used by isolated tests).
    #[must_use]
    pub fn without_web_dist(mut self) -> Self {
        self.web_dist = None;
        self
    }

    #[must_use]
    pub fn web_dist(&self) -> Option<&Path> {
        self.web_dist.as_deref().map(PathBuf::as_path)
    }

    /// Serve a static asset if a web build is configured.
    pub async fn static_response(&self, method: &Method, path: &str) -> Option<Response> {
        static_files::serve(self, method, path).await
    }

    /// Serve a static asset with request header negotiation (`Accept-Encoding`, `If-None-Match`).
    pub(crate) async fn static_response_with_headers(
        &self,
        method: &Method,
        path: &str,
        headers: &HeaderMap,
    ) -> Option<Response> {
        static_files::serve_with_headers(self, method, path, headers).await
    }

    #[must_use]
    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    #[must_use]
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// Ephemeral per-process token accepted on `/api/experimental/mcp/*` by
    /// spawned `opencode mcp` stdio bridge processes.
    #[must_use]
    pub fn mcp_bridge_token(&self) -> &str {
        &self.mcp_bridge_token
    }

    #[must_use]
    pub fn pairing(&self) -> &PairingStore {
        &self.pairing
    }

    #[must_use]
    pub fn bus(&self) -> &broadcast::Sender<Arc<EventEnvelope>> {
        &self.bus
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Publish an event to every connected SSE subscriber.
    pub fn publish(&self, event: EventEnvelope) {
        let _ = self.bus.send(Arc::new(event));
    }
}

//! Shared server state, core wiring, and service accessors.

use std::path::PathBuf;
use std::sync::Arc;

use escape_antigravity::AntigravityService;
use escape_antigravity::acp::{AntigravityAcpManager, ExternalAgentHub};
use escape_config::ConfigService;
use escape_jobs::JobService;
use escape_llm::{Catalog, CatalogCell, SharedLlmClient};
use escape_lsp::LspSupervisor;
use escape_observer::ObserverEngine;
use escape_plugin::PluginRegistry;
use escape_pty::PtyManager;
use escape_runtime::{AutomationService, Runtime};
use escape_store::Store;
use escape_types::{EventEnvelope, ServerInfo};
use tokio::sync::RwLock;
use tokio::sync::broadcast;

use crate::auth;
use crate::data::{self, mcp::McpManager, pty::TicketStore};
use crate::pairing::PairingStore;
use crate::permission::PermissionBroker;
use crate::static_files;

mod accessors;
mod services;

const BUS_CAPACITY: usize = 4096;

/// Shared server state. Cheap to clone; all heavy fields are `Arc`.
#[derive(Clone)]
pub struct AppState {
    info: ServerInfo,
    password: Option<Arc<str>>,
    session_key: Option<[u8; 32]>,
    session_cookie_name: Option<Arc<str>>,
    env_username: Option<Arc<str>>,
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
    automations: Arc<std::sync::RwLock<Option<Arc<AutomationService>>>>,
    antigravity: Option<Arc<AntigravityService>>,
    antigravity_acp: Option<Arc<AntigravityAcpManager>>,
    external_agents: Arc<ExternalAgentHub>,
    llm: Option<Arc<SharedLlmClient>>,
    update_controller: Option<Arc<data::update::UpdateControllerBox>>,
    quota_cache: Arc<RwLock<data::quotas::QuotaCache>>,
    static_cache: Arc<static_files::StaticCache>,
    location_cache: Arc<data::location::LocationCache>,
    model_cache: Arc<data::model::ModelCache>,
    vcs_cache: Arc<data::vcs::VcsCache>,
    fireworks_account_cache: Arc<data::fireworks::FireworksAccountCache>,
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
        let web_dist = std::env::var_os("ESCAPE_WEB_DIST")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .or_else(|| {
                let candidate = std::env::current_dir().ok()?.join("web").join("dist");
                candidate.is_dir().then_some(candidate)
            });
        let allowed_hosts = auth::AllowedHosts::from_bind_hostname(info.hostname.as_deref());
        let mcp_bridge_token: Arc<str> = Arc::from(format!(
            "{}{}",
            escape_types::EventId::new().as_str(),
            escape_types::MessageId::new().as_str()
        ));
        let password: Option<Arc<str>> = password
            .filter(|password| !password.is_empty())
            .map(Arc::from);
        let session_key = password.as_deref().map(crate::session_token::derive_key);
        let env_username = std::env::var("ESCAPE_SERVER_USERNAME")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(Arc::from);
        Self {
            info,
            // Empty means "no authentication", matching upstream `required()`.
            password,
            session_key,
            session_cookie_name: None,
            env_username,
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
            automations: Arc::new(std::sync::RwLock::new(None)),
            antigravity: None,
            antigravity_acp: None,
            external_agents: Arc::new(ExternalAgentHub::new()),
            llm: None,
            update_controller: None,
            quota_cache: data::quotas::new_quota_cache(),
            static_cache: Arc::new(static_files::StaticCache::default()),
            location_cache: Arc::new(data::location::LocationCache::default()),
            model_cache: Arc::new(data::model::ModelCache::default()),
            vcs_cache: Arc::new(data::vcs::VcsCache::default()),
            fireworks_account_cache: Arc::new(data::fireworks::FireworksAccountCache::default()),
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
        self.session_cookie_name = (port != 0).then(|| Arc::from(format!("escape_session_{port}")));
        self
    }

    #[must_use]
    pub fn session_key(&self) -> Option<&[u8; 32]> {
        self.session_key.as_ref()
    }

    #[must_use]
    pub fn session_cookie_name(&self) -> Option<&str> {
        self.session_cookie_name.as_deref()
    }

    #[must_use]
    pub fn env_username(&self) -> Option<&str> {
        self.env_username.as_deref()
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
    /// Build it once at startup with [`crate::catalog_from_config`]; re-parsing the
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
    pub fn model_health(&self) -> Option<Arc<escape_llm::ModelHealth>> {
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
    pub fn key_pool(&self) -> Option<Arc<escape_llm::KeyPool>> {
        self.runtime().map(|runtime| Arc::clone(runtime.key_pool()))
    }
}

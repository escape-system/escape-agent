use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::{HeaderMap, Method};
use axum::response::Response;
use escape_types::{EventEnvelope, ServerInfo};
use tokio::sync::RwLock;
use tokio::sync::broadcast;

use crate::data::pty::TicketStore;
use crate::pairing::PairingStore;
use crate::{data, static_files};

use super::AppState;

impl AppState {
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

    pub(crate) fn vcs_cache(&self) -> &data::vcs::VcsCache {
        &self.vcs_cache
    }

    pub(crate) fn fireworks_account_cache(&self) -> &data::fireworks::FireworksAccountCache {
        &self.fireworks_account_cache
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
    /// spawned `escape-agent mcp` stdio bridge processes.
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

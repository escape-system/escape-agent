//! Live models.dev refresh: fetch the published catalog, cache it, make it the
//! catalog the server serves.
//!
//! Upstream treats models.dev as a **dynamic** source, not a build artifact: the
//! published catalog is authoritative, it is cached on disk, and a refresh
//! announces itself with `models-dev.refreshed`. The embedded snapshot is only
//! the cold-start floor for a machine that has never fetched (this repo keeps
//! startup offline-first, `docs/15-performance.md`), so the first successful
//! fetch replaces it.

mod frontier;
mod openrouter;
mod providers;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_feeds;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use reqwest::Client;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique_cache_temp(path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cache.json");
    path.with_file_name(format!("{name}.{pid}.{seq}.tmp"))
}

use super::Catalog;
use crate::error::LlmError;

pub use frontier::{
    default_nous_models, default_nous_provider, fetch_nous_models, fetch_nous_models_now,
    fetch_nous_models_with_body,
};
pub use openrouter::parse_nous_models;
pub(super) use openrouter::parse_openrouter_shaped;
pub use providers::{
    apply_builtin_providers, apply_provider_models, fetch_opencode_go_models,
    fetch_opencode_go_models_now, fetch_opencode_go_models_with_body, is_plausible_provider_list,
    parse_provider_models, provider_membership,
};

/// Upstream v2 catalog endpoint with full `capabilities.reasoning` and protocol metadata.
pub const DEFAULT_MODELS_V2_URL: &str = "https://models.opencode.ai/experimental/v2.0/api.json?type=chat,decision,image,video,realtime&include=openai-codex,openai-chatgpt";
/// Legacy v1 fallback catalog endpoint (`models.dev`), also kept as [`DEFAULT_MODELS_URL`].
pub const LEGACY_MODELS_URL: &str = "https://models.dev/api.json";
/// Public catalog endpoint used when `OPENCODE_MODELS_URL` is unset (upstream v2 with v1 fallback).
pub const DEFAULT_MODELS_URL: &str = DEFAULT_MODELS_V2_URL;
/// Environment override, matching upstream's `OPENCODE_MODELS_URL`.
pub const MODELS_URL_ENV: &str = "OPENCODE_MODELS_URL";
/// Path override for the on-disk cache.
pub const CACHE_PATH_ENV: &str = "ESCAPE_MODELS_CACHE";
/// Cache file name inside the data directory.
pub const CACHE_FILE: &str = "models-cache.json";
/// Default origin for the `opencode-go` provider's OpenAI-style model list.
pub const OPENCODE_GO_MODELS_URL: &str = "https://opencode.ai/zen/go/v1/models";
/// Environment override for the `opencode-go` provider model list.
pub const OPENCODE_GO_MODELS_URL_ENV: &str = "OPENCODE_GO_MODELS_URL";
/// Built-in provider id for the `opencode-go` subscription.
pub const OPENCODE_GO_PROVIDER_ID: &str = "opencode-go";
/// Built-in provider id for the `opencode` (Zen) feed.
pub const OPENCODE_PROVIDER_ID: &str = "opencode";
/// Upstream inference base all `opencode` feed rows route through.
pub const OPENCODE_INFERENCE_BASE_URL: &str = "https://opencode.ai/inference/openai/v1";
/// Go-subscription inference base.
pub const OPENCODE_GO_INFERENCE_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";
/// Model ids that bridge from the `opencode` feed into `opencode-go` membership.
pub const OPENCODE_GO_FEED_BRIDGE_IDS: &[&str] = &["muse-ember-1.1-free"];
/// Built-in provider id for Nous Research.
pub const NOUS_PROVIDER_ID: &str = "nous";
/// Default inference base URL for Nous Research (`@ai-sdk/openai-compatible`).
pub const NOUS_BASE_URL: &str = "https://inference-api.nousresearch.com/v1";
/// Default live model-list URL for Nous Research.
pub const NOUS_MODELS_URL: &str = "https://inference-api.nousresearch.com/v1/models";
/// Environment override for the `nous` provider model list.
pub const NOUS_MODELS_URL_ENV: &str = "NOUS_MODELS_URL";
/// Cache file name for fetched Nous Research models inside the data directory.
pub const NOUS_CACHE_FILE: &str = "nous-models-cache.json";
/// Cache file name for the fetched `opencode-go` provider model list.
pub const OPENCODE_GO_CACHE_FILE: &str = "opencode-go-models-cache.json";
/// Fetch timeout.
pub const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Interval between background refreshes when the upstream publishes no `ETag`
/// validator (every poll transfers the full catalog body).
pub const REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
/// Interval between cheap conditional polls once the upstream serves an `ETag`:
/// an unchanged catalog answers `304 Not Modified` with no body, so a new
/// provider release becomes visible within minutes instead of hours.
pub const CONDITIONAL_REFRESH_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(5 * 60);
/// Delay before the first background fetch so startup stays offline.
pub const BOOT_DELAY: std::time::Duration = std::time::Duration::from_secs(30);
/// Minimum total models in a plausible catalog publish.
pub const MIN_PLAUSIBLE_MODELS: usize = 100;
/// Minimum models in a plausible provider list.
pub const MIN_PLAUSIBLE_PROVIDER_MODELS: usize = 1;

/// The catalog URL this process should use.
#[must_use]
pub fn models_url() -> String {
    std::env::var(MODELS_URL_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_MODELS_URL.to_owned())
}

/// The `opencode-go` provider model-list URL.
#[must_use]
pub fn opencode_go_models_url() -> String {
    env_url_or(OPENCODE_GO_MODELS_URL_ENV, OPENCODE_GO_MODELS_URL)
}

/// The `nous` (Nous Research) provider model-list URL.
#[must_use]
pub fn nous_models_url() -> String {
    env_url_or(NOUS_MODELS_URL_ENV, NOUS_MODELS_URL)
}

fn env_url_or(env_name: &str, default: &str) -> String {
    std::env::var(env_name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// Where the fetched catalog is cached between runs.
#[must_use]
pub fn cache_path() -> PathBuf {
    data_cache_path(Some(CACHE_PATH_ENV), CACHE_FILE)
}

/// Where the fetched Nous Research model list is cached between runs.
#[must_use]
pub fn nous_cache_path() -> PathBuf {
    data_cache_path(None, NOUS_CACHE_FILE)
}

/// Where the fetched `opencode-go` provider model list is cached between runs.
#[must_use]
pub fn opencode_go_cache_path() -> PathBuf {
    data_cache_path(None, OPENCODE_GO_CACHE_FILE)
}

pub(super) fn data_cache_path(override_env: Option<&str>, file_name: &str) -> PathBuf {
    if let Some(env_name) = override_env
        && let Some(path) = std::env::var_os(env_name)
    {
        return PathBuf::from(path);
    }
    data_dir().join(file_name)
}

pub(super) fn data_dir() -> PathBuf {
    resolve_data_dir_with(
        |key| std::env::var_os(key),
        &std::env::temp_dir(),
        cfg!(windows),
    )
}

/// Resolve the data directory from an injectable environment lookup.
///
/// Order (frozen contract, `docs/35-windows-compatibility.md`):
/// `ESCAPE_DATA_DIR` → `XDG_DATA_HOME/escape-agent` →
/// `HOME/.local/share/escape-agent` → (Windows) `LOCALAPPDATA/escape-agent` →
/// `USERPROFILE/.local/share/escape-agent` → `<temp>/escape-agent`.
#[must_use]
pub(super) fn resolve_data_dir_with<F>(get: F, temp: &Path, windows: bool) -> PathBuf
where
    F: Fn(&str) -> Option<OsString>,
{
    let value = |key: &str| get(key).filter(|value| !value.is_empty());
    if let Some(dir) = value("ESCAPE_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = value("XDG_DATA_HOME") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if let Some(home) = value("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("escape-agent");
    }
    if windows && let Some(dir) = value("LOCALAPPDATA") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if windows && let Some(profile) = value("USERPROFILE") {
        return PathBuf::from(profile)
            .join(".local")
            .join("share")
            .join("escape-agent");
    }
    temp.join("escape-agent")
}

/// Read the cached catalog body, if any.
pub fn read_cache(path: &Path) -> Option<Result<String, String>> {
    match std::fs::read_to_string(path) {
        Ok(body) => Some(Ok(body)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => Some(Err(format!("cannot read {}: {error}", path.display()))),
    }
}

/// Write the cache atomically so kill -9 leaves either the old or the new body.
pub fn write_cache(path: &Path, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let temp = unique_cache_temp(path);
    if let Err(error) = std::fs::write(&temp, body) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("cannot write {}: {error}", temp.display()));
    }
    if let Err(error) = install_cache_file(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("cannot replace {}: {error}", path.display()));
    }
    Ok(())
}

/// Move a written cache file into place. Windows `rename` refuses to replace an
/// existing destination (`ERROR_ALREADY_EXISTS`), so remove the old cache and
/// retry there; unix keeps its atomic rename.
fn install_cache_file(temp: &Path, path: &Path) -> std::io::Result<()> {
    match std::fs::rename(temp, path) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(_) if path.exists() => {
            let _ = std::fs::remove_file(path);
            std::fs::rename(temp, path)
        }
        Err(error) => Err(error),
    }
}

async fn install_cache_file_async(temp: &Path, path: &Path) -> std::io::Result<()> {
    match tokio::fs::rename(temp, path).await {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(_) if tokio::fs::try_exists(path).await.unwrap_or(false) => {
            let _ = tokio::fs::remove_file(path).await;
            tokio::fs::rename(temp, path).await
        }
        Err(error) => Err(error),
    }
}

/// Async version of [`write_cache`] using `tokio::fs` so discovery tasks do
/// not block async executor worker threads.
pub async fn write_cache_async(path: &Path, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let temp = unique_cache_temp(path);
    if let Err(error) = tokio::fs::write(&temp, body).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(format!("cannot write {}: {error}", temp.display()));
    }
    if let Err(error) = install_cache_file_async(&temp, path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(format!("cannot replace {}: {error}", path.display()));
    }
    Ok(())
}

/// Download the published catalog as raw JSON.
pub async fn fetch_live(client: &Client, url: &str) -> Result<String, LlmError> {
    let response = client
        .get(url)
        .timeout(FETCH_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await?;
    let status = response.status();
    let redacted = crate::error::redact_url(url);
    if !status.is_success() {
        return Err(LlmError::Http {
            status: status.as_u16(),
            message: format!("model catalog fetch failed for {redacted}"),
            retry_after_ms: None,
        });
    }
    crate::client::read_text_limited(
        response,
        crate::client::MAX_CATALOG_RESPONSE_BYTES,
        &redacted,
    )
    .await
}

/// Outcome of a conditional catalog fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveFetch {
    /// The upstream answered `304 Not Modified`; the cached body is still current.
    NotModified,
    /// The upstream returned a fresh body and, when it serves one, its `ETag`.
    Modified { body: String, etag: Option<String> },
}

/// Download the published catalog, sending `If-None-Match` when an `ETag` is
/// supplied. A validator mismatch returns the fresh body plus the new `ETag`;
/// a match returns [`LiveFetch::NotModified`] without transferring the body.
pub async fn fetch_live_conditional(
    client: &Client,
    url: &str,
    etag: Option<&str>,
) -> Result<LiveFetch, LlmError> {
    let mut request = client
        .get(url)
        .timeout(FETCH_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(etag) = etag.filter(|value| !value.is_empty()) {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let response = request.send().await?;
    let status = response.status();
    let redacted = crate::error::redact_url(url);
    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(LiveFetch::NotModified);
    }
    if !status.is_success() {
        return Err(LlmError::Http {
            status: status.as_u16(),
            message: format!("model catalog fetch failed for {redacted}"),
            retry_after_ms: None,
        });
    }
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(LiveFetch::Modified {
        body: crate::client::read_text_limited(
            response,
            crate::client::MAX_CATALOG_RESPONSE_BYTES,
            &redacted,
        )
        .await?,
        etag,
    })
}

/// Path of the `ETag` validator stored next to a catalog cache body.
#[must_use]
pub fn cache_etag_path(cache: &Path) -> PathBuf {
    let name = cache
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(CACHE_FILE);
    cache.with_file_name(format!("{name}.etag"))
}

/// Read the stored `ETag` validator for a catalog cache body, if any.
#[must_use]
pub fn read_cache_etag(cache: &Path) -> Option<String> {
    std::fs::read_to_string(cache_etag_path(cache))
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Store (or clear, with `None`) the `ETag` validator for a catalog cache body.
pub fn write_cache_etag(cache: &Path, etag: Option<&str>) -> Result<(), String> {
    let path = cache_etag_path(cache);
    let Some(etag) = etag.map(str::trim).filter(|value| !value.is_empty()) else {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
        };
    };
    write_cache(&path, etag)
}

/// Parse a published body (models.dev v1 or v2) into a standalone catalog.
pub fn parse_live(body: &str) -> Result<Catalog, LlmError> {
    Catalog::from_snapshot(body)
}

/// Consume an owned published body into a compacted catalog, releasing the raw
/// JSON allocation immediately before building the model index.
pub fn parse_live_owned(body: String) -> Result<Catalog, LlmError> {
    Catalog::from_owned_snapshot(body)
}

/// Whether a catalog is complete enough to replace the one being served.
#[must_use]
pub fn is_plausible(catalog: &Catalog) -> bool {
    catalog.model_count() >= MIN_PLAUSIBLE_MODELS
}

/// Replace the cell's catalog with a parsed published body.
pub fn replace_live(cell: &super::CatalogCell, body: &str) -> Result<usize, LlmError> {
    let live = parse_live(body)?;
    let count = live.model_count();
    cell.replace(live);
    Ok(count)
}

/// Build an HTTP client for an explicit, on-demand catalog refresh.
#[must_use]
pub fn client() -> Client {
    Client::new()
}

/// Short-lived HTTP client without idle connection pooling.
#[must_use]
pub fn transient_client() -> Client {
    Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap_or_else(|_| Client::new())
}

async fn fetch_catalog_body(client: &Client, url: &str) -> Result<String, LlmError> {
    match fetch_live(client, url).await {
        Ok(body) => Ok(body),
        Err(error) if url == DEFAULT_MODELS_V2_URL => {
            tracing::debug!(%error, "v2 model catalog fetch failed; falling back to models.dev v1");
            fetch_live(client, LEGACY_MODELS_URL).await
        }
        Err(error) => Err(error),
    }
}

/// Fetch, cache and apply the published catalog exactly once.
pub async fn refresh_now<F>(
    client: &Client,
    url: &str,
    cache: &Path,
    apply: F,
) -> Result<(), String>
where
    F: Fn(&str) -> Result<(), String>,
{
    let body = fetch_catalog_body(client, url)
        .await
        .map_err(|e| e.to_string())?;
    write_cache(cache, &body)?;
    apply(&body).map_err(|error| {
        tracing::warn!(%error, %url, "manual model catalog publish rejected");
        error
    })
}

/// Spawn the background refresh loop: fetch, cache, apply.
#[must_use]
pub fn spawn_refresh_loop<F>(apply: F) -> tokio::task::JoinHandle<()>
where
    F: Fn(&str) -> Result<(), String> + Send + 'static,
{
    tokio::spawn(async move {
        let url = models_url();
        let cache = cache_path();
        let mut first = true;
        loop {
            let delay = if first { BOOT_DELAY } else { REFRESH_INTERVAL };
            first = false;
            tokio::time::sleep(delay).await;
            let Ok(client) = Client::builder().pool_max_idle_per_host(0).build() else {
                continue;
            };
            match fetch_catalog_body(&client, &url).await {
                Ok(body) => {
                    drop(client);
                    if let Err(error) = write_cache(&cache, &body) {
                        tracing::warn!(%error, "model catalog cache write failed");
                    }
                    match apply(&body) {
                        Ok(()) => tracing::info!("model catalog refreshed from {url}"),
                        Err(error) => tracing::warn!(%error, "model catalog publish rejected"),
                    }
                }
                Err(error) => tracing::debug!(%error, "model catalog refresh failed"),
            }
        }
    })
}

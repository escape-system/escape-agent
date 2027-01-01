//! Live catalog parse, cache publish, and refresh-loop helpers.

use std::path::Path;

use reqwest::Client;

use super::Catalog;
use crate::error::LlmError;

use super::{
    BOOT_DELAY, DEFAULT_MODELS_V2_URL, LEGACY_MODELS_URL, MIN_PLAUSIBLE_MODELS, REFRESH_INTERVAL,
    cache_path, fetch_live, models_url, write_cache,
};

/// Parse a published body (models.dev v1 or v2) into a standalone catalog.
pub fn parse_live(body: &str) -> Result<Catalog, LlmError> {
    Catalog::from_snapshot(body)
}

/// Consume an owned published body into a compacted catalog, releasing the raw
/// JSON allocation immediately before building the model index.
pub fn parse_live_owned(body: String) -> Result<Catalog, LlmError> {
    Catalog::from_owned_snapshot(body)
}

/// Parse the cached published catalog from disk without holding the raw JSON.
pub fn parse_live_cache(path: &Path) -> Result<Catalog, LlmError> {
    let file = std::fs::File::open(path).map_err(|error| LlmError::Catalog {
        message: format!("read model catalog cache {}: {error}", path.display()),
    })?;
    Catalog::from_reader(std::io::BufReader::new(file))
}

/// Whether a catalog is complete enough to replace the one being served.
#[must_use]
pub fn is_plausible(catalog: &Catalog) -> bool {
    catalog.model_count() >= MIN_PLAUSIBLE_MODELS
}

/// Replace the cell's catalog with a parsed published body.
pub fn replace_live(cell: &crate::catalog::CatalogCell, body: &str) -> Result<usize, LlmError> {
    let live = parse_live(body)?;
    let count = live.model_count();
    cell.replace(live);
    Ok(count)
}

/// Outcome of a conditional catalog fetch streamed straight to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveFileFetch {
    /// Upstream answered `304 Not Modified`; the cached file stays current.
    NotModified,
    /// Upstream returned a fresh body written atomically to the destination.
    Modified { etag: Option<String> },
}

/// Download the published catalog with `If-None-Match`, streaming the body to
/// `dest` so multi-megabyte JSON never occupies a heap `String`.
pub async fn fetch_live_conditional_to_file(
    client: &Client,
    url: &str,
    etag: Option<&str>,
    dest: &Path,
) -> Result<LiveFileFetch, LlmError> {
    use tokio::io::AsyncWriteExt;

    let mut request = client
        .get(url)
        .timeout(super::FETCH_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(etag) = etag.filter(|value| !value.is_empty()) {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let mut response = request.send().await?;
    let status = response.status();
    let redacted = crate::error::redact_url(url);
    if status == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(LiveFileFetch::NotModified);
    }
    if !status.is_success() {
        return Err(LlmError::Http {
            status: status.as_u16(),
            message: format!("model catalog fetch failed for {redacted}"),
            retry_after_ms: None,
        });
    }
    let next_etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| LlmError::Catalog {
                message: format!("create {}: {error}", parent.display()),
            })?;
    }
    let temp = super::unique_cache_temp(dest);
    let mut file = tokio::fs::File::create(&temp)
        .await
        .map_err(|error| LlmError::Catalog {
            message: format!("create {}: {error}", temp.display()),
        })?;
    let mut written = 0_usize;
    while let Some(chunk) = response.chunk().await? {
        written = written.saturating_add(chunk.len());
        if written > crate::client::MAX_CATALOG_RESPONSE_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(LlmError::Catalog {
                message: format!(
                    "model catalog from {redacted} exceeded {} bytes",
                    crate::client::MAX_CATALOG_RESPONSE_BYTES
                ),
            });
        }
        if let Err(error) = file.write_all(&chunk).await {
            drop(file);
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(LlmError::Catalog {
                message: format!("write {}: {error}", temp.display()),
            });
        }
    }
    if let Err(error) = file.flush().await {
        drop(file);
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(LlmError::Catalog {
            message: format!("flush {}: {error}", temp.display()),
        });
    }
    drop(file);
    if let Err(error) = super::install_cache_file_async(&temp, dest).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(LlmError::Catalog {
            message: format!("replace {}: {error}", dest.display()),
        });
    }
    Ok(LiveFileFetch::Modified { etag: next_etag })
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

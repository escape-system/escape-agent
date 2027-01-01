//! Shared cached HTTP client, HTTPS-only redirect policy, RAII staging cleanup,
//! and subprocess line-pumping helpers for external-agent lifecycle operations.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::mpsc;

use crate::acp::error::{AcpError, Result};
use crate::acp::install::unlock_tree_if_exists;

pub(super) const HTTP_USER_AGENT: &str = "escape-agent";
pub(super) const GITHUB_API_BASE: &str = "https://api.github.com";
pub(super) const MAX_JSON_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;
const JSON_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(windows)]
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Process-wide cached HTTP client configured with HTTPS-only redirects
/// (up to 5 hops; loopback HTTP allowed for offline tests/mirrors) so GitHub
/// Release 302 redirects to CDN objects succeed without rebuilding TLS pools.
pub(super) fn shared_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        let redirect = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECT_HOPS {
                return attempt.error("too many HTTP redirects");
            }
            if is_allowed_remote_url(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("refusing insecure redirect target")
            }
        });
        let mut builder = reqwest::Client::builder()
            .user_agent(HTTP_USER_AGENT)
            .redirect(redirect)
            .connect_timeout(Duration::from_secs(15));
        if let Some(path) = std::env::var_os("SSL_CERT_FILE")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            && let Ok(bytes) = std::fs::read(&path)
            && let Ok(certs) = reqwest::Certificate::from_pem_bundle(&bytes)
        {
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
        }
        builder.build().unwrap_or_else(|err| {
            tracing::warn!(%err, "failed to build shared external-agent HTTP client; using default");
            reqwest::Client::new()
        })
    })
}

/// Validates that `url` uses HTTPS (or loopback HTTP for offline tests/mirrors).
pub(super) fn is_allowed_remote_url(url: &url::Url) -> bool {
    if url.scheme() == "https" && url.host_str().is_some() {
        return true;
    }
    url.scheme() == "http"
        && url.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
        })
}

/// Validates a raw URL string against [`is_allowed_remote_url`].
pub(super) fn is_allowed_remote_url_str(raw: &str) -> bool {
    url::Url::parse(raw.trim()).is_ok_and(|u| is_allowed_remote_url(&u))
}

/// Fetches JSON safely with timeout, status check, and bounded memory cap.
pub(super) async fn fetch_json_bounded(
    url: &str,
    label: &str,
    accept: Option<&str>,
) -> Result<Value> {
    if !is_allowed_remote_url_str(url) {
        return Err(AcpError::InvalidParams(format!(
            "refusing insecure URL for {label}: {url}"
        )));
    }
    let mut req = shared_http_client().get(url);
    if let Some(hdr) = accept {
        req = req.header(reqwest::header::ACCEPT, hdr);
    }
    let resp = tokio::time::timeout(JSON_FETCH_TIMEOUT, req.send())
        .await
        .map_err(|_| AcpError::Timeout(JSON_FETCH_TIMEOUT))?
        .map_err(|err| AcpError::Transport(format!("failed to fetch {label}: {err}")))?;
    if !resp.status().is_success() {
        return Err(AcpError::Transport(format!(
            "{label} returned HTTP {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length()
        && usize::try_from(len).is_ok_and(|n| n > MAX_JSON_RESPONSE_BYTES)
    {
        return Err(AcpError::Protocol(format!(
            "{label} response exceeds {MAX_JSON_RESPONSE_BYTES} byte limit"
        )));
    }
    let body = resp
        .bytes()
        .await
        .map_err(|err| AcpError::Transport(format!("failed to read {label}: {err}")))?;
    if body.len() > MAX_JSON_RESPONSE_BYTES {
        return Err(AcpError::Protocol(format!(
            "{label} response exceeds {MAX_JSON_RESPONSE_BYTES} byte limit"
        )));
    }
    serde_json::from_slice(&body)
        .map_err(|err| AcpError::Protocol(format!("invalid JSON from {label}: {err}")))
}

/// RAII guard removing a temporary staging directory on drop unless disarmed
/// after successful atomic commit.
pub(super) struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            unlock_tree_if_exists(&self.path);
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Spawns a task reading lines from a child pipe into `tx` until EOF or receiver close.
pub(super) fn spawn_line_pump<R>(reader: R, tx: mpsc::Sender<String>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).await.is_err() {
                break;
            }
        }
    });
}

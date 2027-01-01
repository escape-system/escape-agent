//! Streaming release downloader with idle-progress timeout, HTTP `Range`
//! resume, pinned redirect validation, and SHA-256 verification.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use escape_antigravity::acp::archive::ExpectedDigest;
use futures_util::StreamExt;
use reqwest::header::{RANGE, USER_AGENT};
use reqwest::{Client, StatusCode, redirect};
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;

use super::github::validate_download_url;

/// Idle gap allowed between successive response chunks (never a blind total cap).
const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_DOWNLOAD_ATTEMPTS: usize = 3;

pub(crate) fn build_download_client(allow_loopback: bool) -> Result<Client> {
    let policy = redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 6 {
            return attempt.error("too many redirects");
        }
        match validate_download_url(attempt.url().as_str(), allow_loopback) {
            Ok(_) => attempt.follow(),
            Err(err) => attempt.error(err),
        }
    });
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(policy)
        .user_agent(format!("escape-agent/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build release download HTTP client")
}

pub(crate) async fn fetch_text_pinned(
    client: &Client,
    url: &str,
    github_token: Option<&str>,
    allow_loopback: bool,
) -> Result<String> {
    let validated = validate_download_url(url, allow_loopback)?;
    let mut req = client.get(validated).header(
        USER_AGENT,
        format!("escape-agent/{}", env!("CARGO_PKG_VERSION")),
    );
    if let Some(token) = github_token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(token);
    }
    let resp = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, req.send())
        .await
        .context("timed out fetching SHA256SUMS")?
        .context("request SHA256SUMS")?;
    if !resp.status().is_success() {
        bail!("SHA256SUMS download returned HTTP {}", resp.status());
    }
    tokio::time::timeout(CHUNK_IDLE_TIMEOUT, resp.text())
        .await
        .context("timed out reading SHA256SUMS")?
        .context("read SHA256SUMS body")
}

pub(crate) async fn download_verified<F>(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    github_token: Option<&str>,
    allow_loopback: bool,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let validated = validate_download_url(url, allow_loopback)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .await
            .with_context(|| format!("create {}", parent.display()))?;
    }
    let part = dest.with_extension("part");

    let mut last_err = None;
    for attempt in 0..MAX_DOWNLOAD_ATTEMPTS {
        match download_once(
            client,
            validated.as_str(),
            &part,
            github_token,
            &mut on_progress,
        )
        .await
        {
            Ok(bytes) => {
                let expected = expected_sha256.to_owned();
                let verify_path = part.clone();
                tokio::task::spawn_blocking(move || {
                    ExpectedDigest::Sha256(expected).verify_file(&verify_path)
                })
                .await
                .context("join SHA-256 verification task")?
                .map_err(|err| anyhow::anyhow!("{err}"))?;
                fs::rename(&part, dest)
                    .await
                    .with_context(|| format!("rename {} -> {}", part.display(), dest.display()))?;
                return Ok(bytes);
            }
            Err(err) => {
                last_err = Some(err);
                if attempt + 1 < MAX_DOWNLOAD_ATTEMPTS {
                    let backoff = Duration::from_millis(500_u64 * (1_u64 << attempt));
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }
    let _ = fs::remove_file(&part).await;
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("download failed")))
}

async fn download_once<F>(
    client: &Client,
    url: &str,
    part: &Path,
    github_token: Option<&str>,
    on_progress: &mut F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let mut reset_on_416 = false;
    let (resp, existing) = loop {
        let existing = fs::metadata(part).await.map_or(0, |m| m.len());
        let mut req = client.get(url).header(
            USER_AGENT,
            format!("escape-agent/{}", env!("CARGO_PKG_VERSION")),
        );
        if let Some(token) = github_token.filter(|s| !s.is_empty()) {
            req = req.bearer_auth(token);
        }
        if existing > 0 {
            req = req.header(RANGE, format!("bytes={existing}-"));
        }
        let resp = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, req.send())
            .await
            .context("timed out opening release download")?
            .context("send release download request")?;
        if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE && existing > 0 && !reset_on_416 {
            reset_on_416 = true;
            let _ = fs::remove_file(part).await;
            continue;
        }
        break (resp, existing);
    };
    let status = resp.status();
    let (mut file, mut downloaded, total) = if status == StatusCode::PARTIAL_CONTENT && existing > 0
    {
        let content_len = resp.content_length().map(|rem| existing + rem);
        let file = OpenOptions::new()
            .append(true)
            .open(part)
            .await
            .with_context(|| format!("reopen {}", part.display()))?;
        (file, existing, content_len)
    } else if status.is_success() {
        let total = resp.content_length();
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part)
            .await
            .with_context(|| format!("create {}", part.display()))?;
        (file, 0_u64, total)
    } else {
        bail!("release archive download returned HTTP {status}");
    };

    let mut stream = resp.bytes_stream();
    let mut last_reported = downloaded;
    loop {
        let chunk = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, stream.next())
            .await
            .context("release download stalled waiting for next chunk")?;
        let Some(chunk) = chunk else {
            break;
        };
        let bytes = chunk.context("read release archive chunk")?;
        file.write_all(&bytes)
            .await
            .with_context(|| format!("write {}", part.display()))?;
        downloaded = downloaded.saturating_add(bytes.len() as u64);
        if downloaded.saturating_sub(last_reported) >= 256 * 1024 {
            last_reported = downloaded;
            on_progress(downloaded, total);
        }
    }
    file.sync_all()
        .await
        .with_context(|| format!("sync {}", part.display()))?;
    on_progress(downloaded, total);
    Ok(downloaded)
}

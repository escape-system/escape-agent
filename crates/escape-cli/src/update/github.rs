//! Public GitHub Releases API client with `ETag` polling and origin pinning.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use escape_antigravity::acp::archive::ArchiveFormat;
use escape_config::{DEFAULT_UPDATE_REPO, UpdateChannel};
use reqwest::header::{ACCEPT, ETAG, IF_NONE_MATCH, USER_AGENT};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;

pub(crate) const DEFAULT_GITHUB_API_BASE: &str = "https://api.github.com";
const CHECK_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CHECK_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Parsed semver core + optional prerelease identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SemVer {
    pub(crate) major: u64,
    pub(crate) minor: u64,
    pub(crate) patch: u64,
    pub(crate) pre: Vec<String>,
}

impl SemVer {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
        let without_build = without_v
            .split_once('+')
            .map_or(without_v, |(head, _)| head);
        let (core, pre_str) = match without_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        let pre = match pre_str {
            Some(raw_pre) if !raw_pre.is_empty() => raw_pre.split('.').map(str::to_owned).collect(),
            Some(_) => return None,
            None => Vec::new(),
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                            (Ok(na), Ok(nb)) => na.cmp(&nb),
                            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
                            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
                            (Err(_), Err(_)) => a.cmp(b),
                        };
                        if ord != std::cmp::Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) fn is_newer(candidate: &str, current: &str) -> bool {
    match (SemVer::parse(candidate), SemVer::parse(current)) {
        (Some(cand), Some(cur)) => cand > cur,
        _ => false,
    }
}

pub(crate) fn platform_archive_name(
    version: &str,
    os: &str,
    arch: &str,
) -> Result<(String, ArchiveFormat)> {
    let clean = version.trim().trim_start_matches('v');
    match (os, arch) {
        ("linux", "x86_64") => Ok((
            format!("escape-agent-{clean}-linux-x86_64.tar.gz"),
            ArchiveFormat::TarGz,
        )),
        ("windows", "x86_64") => Ok((
            format!("escape-agent-{clean}-windows-x86_64.zip"),
            ArchiveFormat::Zip,
        )),
        _ => bail!("unsupported_platform: no published release archive for {os}/{arch} yet"),
    }
}

pub(crate) fn validate_download_url(raw: &str, allow_loopback: bool) -> Result<Url> {
    let url = Url::parse(raw).with_context(|| format!("invalid download URL: {raw}"))?;
    let host = url.host_str().unwrap_or("");
    if allow_loopback && url.scheme() == "http" && matches!(host, "127.0.0.1" | "localhost" | "::1")
    {
        return Ok(url);
    }
    if url.scheme() != "https" {
        bail!("refusing non-HTTPS release download URL: {raw}");
    }
    if !ALLOWED_DOWNLOAD_HOSTS.contains(&host) {
        bail!("refusing release download from untrusted host `{host}`");
    }
    if host == "github.com"
        && !url
            .path()
            .starts_with(&format!("/{DEFAULT_UPDATE_REPO}/releases/download/"))
    {
        bail!(
            "refusing GitHub download outside `{DEFAULT_UPDATE_REPO}/releases/download/`: {}",
            url.path()
        );
    }
    Ok(url)
}

pub(crate) fn parse_sha256sums(contents: &str, filename: &str) -> Option<String> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if name == filename && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseAsset {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) size: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseInfo {
    pub(crate) version: String,
    pub(crate) html_url: String,
    pub(crate) body: Option<String>,
    pub(crate) archive: ReleaseAsset,
    pub(crate) format: ArchiveFormat,
    pub(crate) sha256sums: ReleaseAsset,
    pub(crate) etag: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum CheckResult {
    NotModified { etag: Option<String> },
    Release(Box<ReleaseInfo>),
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

pub(crate) fn build_api_client() -> Result<Client> {
    Client::builder()
        .connect_timeout(CHECK_CONNECT_TIMEOUT)
        .timeout(CHECK_REQUEST_TIMEOUT)
        .user_agent(format!("escape-agent/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build GitHub release API client")
}

pub(crate) async fn check_latest_release(
    client: &Client,
    api_base: &str,
    channel: UpdateChannel,
    previous_etag: Option<&str>,
    github_token: Option<&str>,
    os: &str,
    arch: &str,
) -> Result<CheckResult> {
    let base = api_base.trim_end_matches('/');
    let url = match channel {
        UpdateChannel::Stable => format!("{base}/repos/{DEFAULT_UPDATE_REPO}/releases/latest"),
        UpdateChannel::Prerelease => {
            format!("{base}/repos/{DEFAULT_UPDATE_REPO}/releases?per_page=10")
        }
    };
    let mut req = client
        .get(&url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(
            USER_AGENT,
            format!("escape-agent/{}", env!("CARGO_PKG_VERSION")),
        );
    if let Some(etag) = previous_etag.filter(|s| !s.is_empty()) {
        req = req.header(IF_NONE_MATCH, etag);
    }
    if let Some(token) = github_token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("fetch GitHub releases from {url}"))?;
    let etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if resp.status() == StatusCode::NOT_MODIFIED {
        return Ok(CheckResult::NotModified {
            etag: etag.or_else(|| previous_etag.map(str::to_owned)),
        });
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        bail!(
            "GitHub release check failed with HTTP {status}: {}",
            body.chars().take(240).collect::<String>()
        );
    }
    let chosen = match channel {
        UpdateChannel::Stable => {
            let release: GhRelease = resp.json().await.context("decode GitHub release JSON")?;
            release
        }
        UpdateChannel::Prerelease => {
            let list: Vec<GhRelease> = resp.json().await.context("decode GitHub releases JSON")?;
            list.into_iter()
                .filter(|r| !r.draft && SemVer::parse(&r.tag_name).is_some())
                .max_by(|a, b| {
                    let va = SemVer::parse(&a.tag_name);
                    let vb = SemVer::parse(&b.tag_name);
                    va.cmp(&vb)
                })
                .context("no published releases found")?
        }
    };
    release_info_from_gh(chosen, etag, os, arch).map(|info| CheckResult::Release(Box::new(info)))
}

pub(crate) async fn fetch_release_by_tag(
    client: &Client,
    api_base: &str,
    tag: &str,
    github_token: Option<&str>,
    os: &str,
    arch: &str,
) -> Result<ReleaseInfo> {
    let base = api_base.trim_end_matches('/');
    let normalized_tag = if tag.starts_with('v') {
        tag.to_owned()
    } else {
        format!("v{tag}")
    };
    let url = format!("{base}/repos/{DEFAULT_UPDATE_REPO}/releases/tags/{normalized_tag}");
    let mut req = client
        .get(&url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(
            USER_AGENT,
            format!("escape-agent/{}", env!("CARGO_PKG_VERSION")),
        );
    if let Some(token) = github_token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(token);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("fetch release tag {normalized_tag}"))?;
    if !resp.status().is_success() {
        bail!(
            "GitHub release {normalized_tag} returned HTTP {}",
            resp.status()
        );
    }
    let etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let release: GhRelease = resp.json().await.context("decode release JSON")?;
    release_info_from_gh(release, etag, os, arch)
}

fn release_info_from_gh(
    release: GhRelease,
    etag: Option<String>,
    os: &str,
    arch: &str,
) -> Result<ReleaseInfo> {
    let version = release.tag_name.trim().trim_start_matches('v').to_owned();
    if SemVer::parse(&version).is_none() {
        bail!("release tag `{}` is not valid semver", release.tag_name);
    }
    let (archive_name, format) = platform_archive_name(&version, os, arch)?;
    let archive_asset = release
        .assets
        .iter()
        .find(|a| a.name == archive_name)
        .with_context(|| {
            format!(
                "release {} is missing asset `{archive_name}`",
                release.tag_name
            )
        })?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .with_context(|| format!("release {} is missing asset `SHA256SUMS`", release.tag_name))?;
    Ok(ReleaseInfo {
        version,
        html_url: release.html_url,
        body: release.body,
        archive: ReleaseAsset {
            name: archive_asset.name.clone(),
            url: archive_asset.browser_download_url.clone(),
            size: archive_asset.size,
        },
        format,
        sha256sums: ReleaseAsset {
            name: sums_asset.name.clone(),
            url: sums_asset.browser_download_url.clone(),
            size: sums_asset.size,
        },
        etag,
    })
}

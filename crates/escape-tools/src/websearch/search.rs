//! HTTP search backends (`SearXNG` JSON with `DuckDuckGo` HTML fallback) and bounded body reading.

use std::time::Duration;

use reqwest::Client;
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, LOCATION};
use url::Url;

use crate::ToolError;
use crate::webfetch::guard::{validate_target, verify_remote};
use crate::webfetch::{BodyBuffer, MAX_REDIRECTS};

use super::parse::{parse_ddg_html, parse_searxng_json};
use super::{MAX_SEARCH_BODY_BYTES, SearchHit};

pub(super) async fn read_bounded_text(
    mut response: reqwest::Response,
    label: &str,
) -> Result<String, ToolError> {
    let mut buffer = BodyBuffer::with_limit(MAX_SEARCH_BODY_BYTES);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ToolError::new(format!("Failed to read {label} response: {error}")))?
    {
        buffer.push(&chunk);
        if buffer.truncated() {
            break;
        }
    }
    Ok(String::from_utf8_lossy(buffer.bytes()).into_owned())
}

pub(super) async fn search_searxng(
    client: &Client,
    base_url: &str,
    query: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<SearchHit>, ToolError> {
    let mut url = Url::parse(base_url).map_err(|error| {
        ToolError::new(format!("Invalid ESCAPE_SEARXNG_URL `{base_url}`: {error}"))
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ToolError::new(format!(
            "Invalid ESCAPE_SEARXNG_URL `{base_url}`: expected http:// or https://"
        )));
    }
    if !url.path().ends_with("/search") {
        let trimmed = url.path().trim_end_matches('/').to_owned();
        url.set_path(&format!("{trimmed}/search"));
    }
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("format", "json");

    let initial_host = url.host_str().map(str::to_owned);
    let initial_port = url.port_or_known_default();
    let mut current_url = url;
    let mut redirects = 0_usize;
    let response = loop {
        let resp = if current_url.host_str() == initial_host.as_deref()
            && current_url.port_or_known_default() == initial_port
        {
            client
                .get(current_url.clone())
                .timeout(timeout)
                .header(ACCEPT, "application/json")
                .send()
                .await
                .map_err(|error| ToolError::new(format!("SearXNG request failed: {error}")))?
        } else {
            let target = validate_target(&current_url, current_url.as_str()).await?;
            let vetted = crate::webfetch::fetch::build_client(timeout, &target)?;
            let resp = vetted
                .get(target.url.clone())
                .timeout(timeout)
                .header(ACCEPT, "application/json")
                .send()
                .await
                .map_err(|error| ToolError::new(format!("SearXNG request failed: {error}")))?;
            verify_remote(&target, &resp)?;
            resp
        };
        if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok())
        {
            if redirects >= MAX_REDIRECTS {
                return Err(ToolError::new("Too many SearXNG redirects"));
            }
            current_url = current_url
                .join(loc)
                .map_err(|e| ToolError::new(format!("Invalid SearXNG redirect: {e}")))?;
            redirects += 1;
            continue;
        }
        break resp;
    };
    if !response.status().is_success() {
        return Err(ToolError::new(format!(
            "SearXNG returned HTTP {}",
            response.status()
        )));
    }
    let body = read_bounded_text(response, "SearXNG").await?;
    parse_searxng_json(&body, limit)
}

pub(super) async fn search_ddg(
    query: &str,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<SearchHit>, ToolError> {
    let mut url =
        Url::parse("https://html.duckduckgo.com/html/").expect("static DuckDuckGo URL is valid");
    url.query_pairs_mut().append_pair("q", query);

    let mut target = validate_target(&url, url.as_str()).await?;
    let mut redirects = 0_usize;
    let response = loop {
        let client = crate::webfetch::fetch::build_client(timeout, &target)?;
        let resp = client
            .get(target.url.clone())
            .timeout(timeout)
            .header(
                ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await
            .map_err(|error| ToolError::new(format!("Web search request failed: {error}")))?;
        verify_remote(&target, &resp)?;
        if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok())
        {
            if redirects >= MAX_REDIRECTS {
                return Err(ToolError::new("Too many web search redirects"));
            }
            let next_url = target
                .url
                .join(loc)
                .map_err(|e| ToolError::new(format!("Invalid redirect target: {e}")))?;
            target = validate_target(&next_url, next_url.as_str()).await?;
            redirects += 1;
            continue;
        }
        break resp;
    };
    if !response.status().is_success() {
        return Err(ToolError::new(format!(
            "Web search returned HTTP {}",
            response.status()
        )));
    }
    let html = read_bounded_text(response, "web search").await?;
    Ok(parse_ddg_html(&html, limit))
}

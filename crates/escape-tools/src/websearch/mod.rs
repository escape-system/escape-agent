//! `websearch` tool: zero-config web search (`DuckDuckGo` HTML + optional `SearXNG` JSON).
//!
//! By default, queries `https://html.duckduckgo.com/html/` and extracts result
//! titles, canonical URLs, and snippets into compact Markdown. When the
//! `ESCAPE_SEARXNG_URL` environment variable is set, queries `{ESCAPE_SEARXNG_URL}/search?format=json`
//! first and falls back to `DuckDuckGo` HTML if needed.
//!
//! The facade holds the tool, its constants and [`SearchHit`]; HTTP search
//! backends and bounded response reading live in [`search`], `SearXNG` JSON and
//! `DuckDuckGo` HTML parsing in [`parse`].

mod parse;
mod search;
#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use reqwest::redirect::Policy;
use serde_json::{Value, json};

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};
use search::{search_ddg, search_searxng};

pub use parse::{parse_ddg_html, parse_searxng_json};

/// Default number of search results returned.
pub const DEFAULT_NUM_RESULTS: usize = 8;
/// Maximum number of search results returned.
pub const MAX_NUM_RESULTS: usize = 20;
/// Maximum response body size retained for search backends (1 MiB).
pub const MAX_SEARCH_BODY_BYTES: usize = 1024 * 1024;
/// Default request timeout in seconds.
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 20;
/// Upper bound for the request timeout in seconds.
pub const MAX_TIMEOUT_SECONDS: u64 = 60;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

fn shared_search_client() -> Result<Client, ToolError> {
    static BASE_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    match BASE_CLIENT.get_or_init(|| {
        Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .user_agent(USER_AGENT)
            .build()
            .map_err(|error| error.to_string())
    }) {
        Ok(client) => Ok(client.clone()),
        Err(error) => Err(ToolError::new(format!(
            "Unable to create HTTP client: {error}"
        ))),
    }
}

/// A single extracted search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// `websearch` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct WebsearchTool;

#[async_trait]
impl Tool for WebsearchTool {
    fn name(&self) -> &str {
        "websearch"
    }

    fn description(&self) -> &str {
        "Search the web for a query and return top results (title, URL, and snippet) in Markdown. Works out of the box without API keys via DuckDuckGo HTML search, or uses a custom SearXNG instance when `ESCAPE_SEARXNG_URL` is set. Follow up with `webfetch` on a returned URL when you need the full page content."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query to look up on the web"
                },
                "numResults": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_NUM_RESULTS,
                    "description": "Maximum number of search results to return (0 or omitted uses default 8, maximum 20)"
                },
                "timeout": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_TIMEOUT_SECONDS,
                    "description": "Optional timeout in seconds (0 or omitted uses default 20, maximum 60)"
                }
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, _ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let (trimmed, num_results, timeout) = parse_search_args(&input)?;

        let client = shared_search_client()?;

        let (hits, provider) = if let Ok(searxng) = std::env::var("ESCAPE_SEARXNG_URL")
            && !searxng.trim().is_empty()
        {
            match search_searxng(&client, searxng.trim(), &trimmed, num_results, timeout).await {
                Ok(hits) if !hits.is_empty() => (hits, "searxng"),
                _ => (
                    search_ddg(&trimmed, num_results, timeout).await?,
                    "duckduckgo",
                ),
            }
        } else {
            (
                search_ddg(&trimmed, num_results, timeout).await?,
                "duckduckgo",
            )
        };

        let output = format_hits(&trimmed, &hits);
        let metadata = json!({
            "query": trimmed,
            "provider": provider,
            "count": hits.len(),
        });
        Ok(ToolResult::new(Some(output), None, Some(metadata)))
    }
}

pub(super) fn parse_search_args(input: &Value) -> Result<(String, usize, Duration), ToolError> {
    let query = util::required_string(input, "query")?;
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(ToolError::new(
            "Invalid arguments: `query` must not be empty",
        ));
    }
    let num_results = match util::optional_u64(input, "numResults")? {
        None | Some(0) => DEFAULT_NUM_RESULTS,
        Some(value) if value > MAX_NUM_RESULTS as u64 => {
            return Err(ToolError::new(format!(
                "Invalid arguments: `numResults` must be between 1 and {MAX_NUM_RESULTS} (or 0 for default)"
            )));
        }
        Some(value) => usize::try_from(value).unwrap_or(DEFAULT_NUM_RESULTS),
    };
    let timeout_secs = util::optional_u64(input, "timeout")?
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    if timeout_secs > MAX_TIMEOUT_SECONDS {
        return Err(ToolError::new(format!(
            "Invalid arguments: `timeout` must be between 1 and {MAX_TIMEOUT_SECONDS} seconds (or 0 for default)"
        )));
    }
    Ok((
        trimmed.to_owned(),
        num_results,
        Duration::from_secs(timeout_secs),
    ))
}

fn format_hits(query: &str, hits: &[SearchHit]) -> String {
    if hits.is_empty() {
        return format!("No web search results found for `{query}`.");
    }
    let mut out = format!("Web search results for `{query}`:\n\n");
    for (idx, hit) in hits.iter().enumerate() {
        let _ = writeln!(out, "{}. **[{}]({})**", idx + 1, hit.title, hit.url);
        let _ = writeln!(out, "   URL: {}", hit.url);
        if !hit.snippet.is_empty() {
            let _ = writeln!(out, "   {}", hit.snippet);
        }
        out.push('\n');
    }
    out.trim_end().to_owned()
}

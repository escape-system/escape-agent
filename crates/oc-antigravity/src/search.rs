//! Grounded Google Search (`google_search`) and URL context analysis tool via Cloud Code Assist.

use crate::accounts::ModelFamily;
use crate::constants::{
    ANTIGRAVITY_PROVIDER_ID, HeaderStyle, SEARCH_MODEL, SEARCH_SYSTEM_INSTRUCTION,
    SEARCH_THINKING_BUDGET_DEEP, SEARCH_THINKING_BUDGET_FAST, SEARCH_TIMEOUT_MS, headers_for_style,
};
use crate::error::{AntigravityError, Result};
use crate::rotation::{extract_retry_info_from_body, parse_rate_limit_reason};
use crate::service::AntigravityService;
use async_trait::async_trait;
use oc_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::time::Duration;

#[derive(Debug, Deserialize)]
struct GoogleSearchInput {
    query: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    thinking: Option<bool>,
}

/// Citation returned by Google Search grounding metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCitation {
    /// Grounding source title.
    pub title: String,
    /// Grounding source URL.
    pub uri: String,
}

/// Structured output returned by executing [`execute_google_search`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleSearchOutput {
    /// Answer body synthesized by Gemini 2.5 Flash grounding.
    pub answer: String,
    /// Grounding web citations.
    pub citations: Vec<SearchCitation>,
    /// Grounding search queries issued upstream.
    pub web_search_queries: Vec<String>,
    /// URL retrieval metadata entries when `urls` were requested.
    pub url_statuses: Vec<(String, String)>,
}

impl GoogleSearchOutput {
    /// Format answer + citations + search queries into Markdown output for tool responses.
    #[must_use]
    pub fn to_markdown(&self, max_results: Option<u32>) -> String {
        let mut out = self.answer.trim().to_owned();
        if !self.citations.is_empty() {
            out.push_str("\n\n### Sources\n");
            let limit = max_results.map_or(self.citations.len(), |m| m as usize);
            for (idx, cite) in self.citations.iter().take(limit).enumerate() {
                let raw_label = if cite.title.trim().is_empty() {
                    cite.uri.as_str()
                } else {
                    cite.title.as_str()
                };
                let label = escape_markdown_label(raw_label);
                let safe_uri = escape_markdown_url(&cite.uri);
                let _ = writeln!(out, "{}. [{}]({})", idx + 1, label, safe_uri);
            }
        }
        if !self.url_statuses.is_empty() {
            out.push_str("\n### URL Context\n");
            for (url, status) in &self.url_statuses {
                let _ = writeln!(out, "- {url}: {status}");
            }
        }
        if !self.web_search_queries.is_empty() {
            out.push_str("\n_Queries searched:_ ");
            out.push_str(&self.web_search_queries.join(", "));
            out.push('\n');
        }
        out
    }
}

/// Native `oc-tools::Tool` exposing Antigravity's grounded `google_search` + `url_context`.
#[derive(Debug, Clone)]
pub struct GoogleSearchTool {
    service: AntigravityService,
}

impl GoogleSearchTool {
    /// Wrap an initialized [`AntigravityService`].
    #[must_use]
    pub const fn new(service: AntigravityService) -> Self {
        Self { service }
    }
}

#[async_trait]
impl Tool for GoogleSearchTool {
    fn name(&self) -> &'static str {
        "google_search"
    }

    fn description(&self) -> &'static str {
        "Search the live web using Google Search grounding and optionally analyze specific URLs via Gemini."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query or question to answer using Google Search grounding"
                },
                "urls": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional specific URLs to inspect alongside web search"
                },
                "thinking": {
                    "type": "boolean",
                    "description": "Set true for deeper multi-step reasoning during search"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(
        &self,
        _ctx: &ToolContext,
        input: Value,
    ) -> std::result::Result<ToolResult, ToolError> {
        let parsed: GoogleSearchInput = serde_json::from_value(input)
            .map_err(|err| ToolError::new(format!("invalid google_search input: {err}")))?;
        if parsed.query.trim().is_empty() {
            return Err(ToolError::new(
                "google_search `query` must not be empty".to_owned(),
            ));
        }

        let output =
            execute_google_search(&self.service, &parsed.query, &parsed.urls, parsed.thinking)
                .await
                .map_err(|err| ToolError::new(err.to_string()))?;

        let max_results = self.service.config().web_search.max_results;
        let rendered = output.to_markdown(max_results);
        Ok(ToolResult::text(rendered).with_metadata(json!({
            "provider": ANTIGRAVITY_PROVIDER_ID,
            "citations": output.citations,
            "queries": output.web_search_queries,
        })))
    }
}

fn escape_markdown_label(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '[' | ']' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn escape_markdown_url(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            ' ' => out.push_str("%20"),
            '\r' | '\n' => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn validate_search_urls(urls: &[String]) -> Result<Vec<String>> {
    let mut clean = Vec::with_capacity(urls.len());
    for raw in urls {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains(['\r', '\n']) {
            return Err(AntigravityError::Config(
                "google_search URL must not be empty or contain newlines".to_owned(),
            ));
        }
        let parsed = url::Url::parse(trimmed).map_err(|err| {
            AntigravityError::Config(format!("invalid google_search URL '{trimmed}': {err}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(AntigravityError::Config(format!(
                "unsupported google_search URL scheme '{}'; only http and https are allowed",
                parsed.scheme()
            )));
        }
        clean.push(parsed.to_string());
    }
    Ok(clean)
}

/// Execute a Cloud Code Assist `/v1internal:generateContent` grounded search request.
pub async fn execute_google_search(
    service: &AntigravityService,
    query: &str,
    urls: &[String],
    deep_thinking: Option<bool>,
) -> Result<GoogleSearchOutput> {
    let validated_urls = validate_search_urls(urls)?;
    let cfg = service.config();
    let deep = deep_thinking.unwrap_or(matches!(
        cfg.web_search.default_mode,
        crate::config::SearchMode::Deep
    ));
    let thinking_budget = if deep {
        SEARCH_THINKING_BUDGET_DEEP
    } else {
        SEARCH_THINKING_BUDGET_FAST
    };

    let mut prompt = query.trim().to_owned();
    if !validated_urls.is_empty() {
        prompt.push_str("\n\nURLs to inspect:\n");
        for u in &validated_urls {
            let _ = writeln!(prompt, "- {u}");
        }
    }

    let mut tools = vec![json!({ "googleSearch": {} })];
    if !validated_urls.is_empty() {
        tools.push(json!({ "urlContext": {} }));
    }

    let hub_version = service.version().current();
    let url = format!(
        "{}/v1internal:generateContent",
        service.endpoints().antigravity_endpoint
    );
    let headers = headers_for_style(HeaderStyle::Antigravity, &hub_version);

    let max_accounts = service.account_count().max(1);
    let mut tried_hashes = HashSet::new();
    let mut last_err: Option<AntigravityError> = None;

    for _ in 0..max_accounts {
        let selected = match service.select_account_for_request_excluding_hashes(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            SEARCH_MODEL,
            &tried_hashes,
            None,
        ) {
            Ok(Some(picked)) => picked,
            Ok(None) => break,
            Err(err) => {
                last_err = Some(err);
                break;
            }
        };
        let account_hash = selected.account.token_hash.clone();
        tried_hashes.insert(account_hash.clone());

        match execute_search_with_account(
            service,
            &account_hash,
            &url,
            &headers,
            &prompt,
            &tools,
            thinking_budget,
        )
        .await
        {
            Ok(Some(out)) => return Ok(out),
            Ok(None) => {}
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        AntigravityError::NoAccounts("no usable Antigravity account for google_search".to_owned())
    }))
}

fn build_search_payload(
    project_id: &str,
    prompt: &str,
    tools: &[Value],
    thinking_budget: u32,
) -> Value {
    json!({
        "project": project_id,
        "model": SEARCH_MODEL,
        "request": {
            "contents": [{
                "role": "user",
                "parts": [{ "text": prompt }]
            }],
            "systemInstruction": {
                "role": "user",
                "parts": [{ "text": SEARCH_SYSTEM_INSTRUCTION }]
            },
            "tools": tools,
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingBudget": thinking_budget,
                    "includeThoughts": false
                }
            }
        },
        "requestType": "agent",
        "userAgent": "antigravity"
    })
}

async fn execute_search_with_account(
    service: &AntigravityService,
    account_hash: &str,
    url: &str,
    headers: &crate::constants::HeaderSet,
    prompt: &str,
    tools: &[Value],
    thinking_budget: u32,
) -> Result<Option<GoogleSearchOutput>> {
    let mut creds = match service
        .credentials_for_account_by_hash(account_hash, false)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            service.refund_token_by_hash(account_hash);
            return Err(err);
        }
    };

    let mut refreshed_on_401 = false;
    loop {
        let payload = build_search_payload(&creds.project_id, prompt, tools, thinking_budget);
        let mut req = service
            .http_client()
            .post(url)
            .timeout(Duration::from_millis(SEARCH_TIMEOUT_MS))
            .bearer_auth(&creds.access_token)
            .header("Content-Type", "application/json")
            .json(&payload);
        for (k, v) in headers.to_pairs() {
            req = req.header(k, v);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                service.refund_token_by_hash(account_hash);
                let _ = service.mark_failure_by_hash(account_hash);
                return Err(err.into());
            }
        };
        let status = resp.status().as_u16();
        if resp.status().is_success() {
            let body_json: Value = match resp.json().await {
                Ok(v) => v,
                Err(err) => {
                    service.refund_token_by_hash(account_hash);
                    return Err(err.into());
                }
            };
            service.mark_success_by_hash(account_hash);
            return Ok(Some(parse_grounding_response(&body_json)));
        }

        if status == 401 && !refreshed_on_401 {
            refreshed_on_401 = true;
            match service
                .credentials_for_account_by_hash(account_hash, true)
                .await
            {
                Ok(new_creds) => {
                    creds = new_creds;
                    continue;
                }
                Err(err) => {
                    service.refund_token_by_hash(account_hash);
                    return Err(err);
                }
            }
        }

        let retry_hdr = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let retry_ms_hdr = resp
            .headers()
            .get("retry-after-ms")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = resp.text().await.unwrap_or_default();
        service.refund_token_by_hash(account_hash);

        if status == 429 || matches!(status, 503 | 529) {
            let reason = parse_rate_limit_reason(status, &body);
            let retry_delay_ms =
                extract_retry_info_from_body(&body, retry_hdr.as_deref(), retry_ms_hdr.as_deref());
            service.mark_rate_limited_by_hash(
                account_hash,
                ModelFamily::Gemini,
                HeaderStyle::Antigravity,
                Some(SEARCH_MODEL),
                reason,
                retry_delay_ms,
            );
            return Err(AntigravityError::Upstream { status, body });
        }
        return Err(AntigravityError::Upstream { status, body });
    }
}

fn parse_grounding_response(body: &Value) -> GoogleSearchOutput {
    let inner = body.get("response").unwrap_or(body);
    let candidate = inner
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let mut answer = String::new();
    if let Some(parts) = candidate
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                answer.push_str(text);
            }
        }
    }

    let mut citations = Vec::new();
    let mut web_search_queries = Vec::new();
    if let Some(meta) = candidate.and_then(|c| c.get("groundingMetadata")) {
        if let Some(chunks) = meta.get("groundingChunks").and_then(Value::as_array) {
            for chunk in chunks {
                if let Some(web) = chunk.get("web")
                    && let Some(uri) = web.get("uri").and_then(Value::as_str)
                {
                    let title = web
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    citations.push(SearchCitation {
                        title,
                        uri: uri.to_owned(),
                    });
                }
            }
        }
        if let Some(queries) = meta.get("webSearchQueries").and_then(Value::as_array) {
            for q in queries {
                if let Some(s) = q.as_str() {
                    web_search_queries.push(s.to_owned());
                }
            }
        }
    }

    let mut url_statuses = Vec::new();
    if let Some(entries) = candidate
        .and_then(|c| c.get("urlContextMetadata"))
        .and_then(|m| m.get("urlMetadata"))
        .and_then(Value::as_array)
    {
        for entry in entries {
            if let (Some(u), Some(status)) = (
                entry.get("retrievedUrl").and_then(Value::as_str),
                entry.get("urlRetrievalStatus").and_then(Value::as_str),
            ) {
                url_statuses.push((u.to_owned(), status.to_owned()));
            }
        }
    }

    GoogleSearchOutput {
        answer,
        citations,
        web_search_queries,
        url_statuses,
    }
}

//! Native `escape-tools::Tool` wrapper exposing `google_search`.

use super::execute::execute_google_search;
use crate::constants::ANTIGRAVITY_PROVIDER_ID;
use crate::service::AntigravityService;
use async_trait::async_trait;
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Deserialize)]
struct GoogleSearchInput {
    query: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    thinking: Option<bool>,
}

/// Native `escape-tools::Tool` exposing Antigravity's grounded `google_search` + `url_context`.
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
        let urls: Vec<String> = parsed
            .urls
            .into_iter()
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .collect();

        let output = execute_google_search(&self.service, &parsed.query, &urls, parsed.thinking)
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

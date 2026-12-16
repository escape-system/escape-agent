//! Search result types and Markdown rendering.

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Citation returned by Google Search grounding metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCitation {
    /// Grounding source title.
    pub title: String,
    /// Grounding source URL.
    pub uri: String,
}

/// Structured output returned by executing [`super::execute::execute_google_search`].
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

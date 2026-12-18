//! Parsing of `SearXNG` JSON and `DuckDuckGo` HTML search results.

use serde_json::Value;
use url::Url;

use crate::ToolError;
use crate::webfetch::html_to_text;

use super::SearchHit;

/// Parse `SearXNG` JSON output into up to `limit` [`SearchHit`]s.
pub fn parse_searxng_json(body: &str, limit: usize) -> Result<Vec<SearchHit>, ToolError> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|error| ToolError::new(format!("Invalid SearXNG JSON: {error}")))?;
    let Some(items) = parsed.get("results").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut hits = Vec::new();
    for item in items {
        if hits.len() >= limit {
            break;
        }
        let Some(url) = item.get("url").and_then(Value::as_str) else {
            continue;
        };
        if url.trim().is_empty() {
            continue;
        }
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(url)
            .to_owned();
        let snippet = item
            .get("content")
            .and_then(Value::as_str)
            .map(|text| html_to_text(text).replace('\n', " "))
            .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url: url.trim().to_owned(),
            snippet: snippet.trim().to_owned(),
        });
    }
    Ok(hits)
}

/// Parse `DuckDuckGo` HTML (`html.duckduckgo.com/html/`) results into up to `limit` [`SearchHit`]s.
pub fn parse_ddg_html(html: &str, limit: usize) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut rest = html;
    while hits.len() < limit {
        let Some(anchor_pos) = find_result_anchor(rest) else {
            break;
        };
        rest = &rest[anchor_pos..];
        let Some(tag_end) = rest.find('>') else {
            break;
        };
        let open_tag = &rest[..tag_end];
        let after_open = &rest[tag_end + 1..];
        let Some(close_a) = after_open.find("</a>") else {
            rest = after_open;
            continue;
        };
        let raw_title = &after_open[..close_a];
        let raw_href = extract_attr(open_tag, "href").unwrap_or_default();
        rest = &after_open[close_a + 4..];

        let next_anchor = find_result_anchor(rest).unwrap_or(rest.len());
        let window = &rest[..next_anchor];
        let snippet = extract_snippet(window);

        let url = unwrap_ddg_url(&raw_href);
        if url.is_empty() || url.starts_with("https://duckduckgo.com/y.js") {
            continue;
        }
        let title = html_to_text(raw_title).replace('\n', " ");
        let title = title.trim();
        if title.is_empty() {
            continue;
        }
        hits.push(SearchHit {
            title: title.to_owned(),
            url,
            snippet,
        });
    }
    hits
}

fn find_result_anchor(haystack: &str) -> Option<usize> {
    haystack
        .find("class=\"result__a\"")
        .or_else(|| haystack.find("class='result__a'"))
        .and_then(|class_pos| haystack[..class_pos].rfind("<a"))
}

fn extract_snippet(window: &str) -> String {
    let Some(class_pos) = window
        .find("class=\"result__snippet\"")
        .or_else(|| window.find("class='result__snippet'"))
    else {
        return String::new();
    };
    let after_class = &window[class_pos..];
    let Some(tag_end) = after_class.find('>') else {
        return String::new();
    };
    let body = &after_class[tag_end + 1..];
    let close = body
        .find("</a>")
        .or_else(|| body.find("</div>"))
        .or_else(|| body.find("</span>"))
        .unwrap_or(body.len());
    html_to_text(&body[..close])
        .replace('\n', " ")
        .trim()
        .to_owned()
}

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let double = format!("{attr}=\"");
    if let Some(start) = tag.find(&double) {
        let rest = &tag[start + double.len()..];
        let end = rest.find('"')?;
        return Some(rest[..end].replace("&amp;", "&"));
    }
    let single = format!("{attr}='");
    if let Some(start) = tag.find(&single) {
        let rest = &tag[start + single.len()..];
        let end = rest.find('\'')?;
        return Some(rest[..end].replace("&amp;", "&"));
    }
    None
}

fn unwrap_ddg_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let candidate = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        trimmed.to_owned()
    };
    if let Ok(parsed) = Url::parse(&candidate) {
        for (key, value) in parsed.query_pairs() {
            if key == "uddg" && (value.starts_with("http://") || value.starts_with("https://")) {
                return value.into_owned();
            }
        }
    }
    if candidate.starts_with("http://") || candidate.starts_with("https://") {
        candidate
    } else {
        String::new()
    }
}

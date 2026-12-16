//! Grounding response parsing for `google_search`.

use super::types::{GoogleSearchOutput, SearchCitation};
use serde_json::Value;

pub(super) fn parse_grounding_response(body: &Value) -> GoogleSearchOutput {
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

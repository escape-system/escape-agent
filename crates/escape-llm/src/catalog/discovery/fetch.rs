use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderName, HeaderValue};
use reqwest::{Client, RequestBuilder};
use serde_json::Value;

use super::super::refresh::FETCH_TIMEOUT;
use super::{
    DiscoveredModels, DiscoveryApi, DiscoveryAuth, DiscoveryTarget, MAX_DISCOVERY_PAGES,
    parse_discovery_body,
};
use crate::error::LlmError;

const ANTHROPIC_PAGE_LIMIT: &str = "1000";
const ANTHROPIC_VERSION: &str = "2023-06-01";

pub(super) async fn fetch_anthropic_pages(
    client: &Client,
    target: &DiscoveryTarget,
) -> Result<DiscoveredModels, LlmError> {
    let url = anthropic_models_url(&target.base_url);
    let mut pages = Pages::new("data");
    let mut after_id: Option<String> = None;
    for page_index in 0..MAX_DISCOVERY_PAGES {
        let mut query: Vec<(&str, &str)> = vec![("limit", ANTHROPIC_PAGE_LIMIT)];
        if let Some(cursor) = after_id.as_deref() {
            query.push(("after_id", cursor));
        }
        let raw = get_body(client, &url, target, &query).await?;
        let page = parse_page_body(&raw, "anthropic")?;
        if page.get("data").and_then(Value::as_array).is_none() {
            return Err(LlmError::Catalog {
                message: "anthropic model list has no `data` array".to_owned(),
            });
        }
        let has_more = page
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        after_id = page
            .get("last_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        pages.absorb(raw, page)?;
        if !has_more || after_id.is_none() {
            break;
        }
        if page_index + 1 == MAX_DISCOVERY_PAGES {
            tracing::warn!(
                provider = %target.provider_id,
                pages = MAX_DISCOVERY_PAGES,
                "anthropic model discovery stopped at the page limit"
            );
        }
    }
    pages.finish(target)
}

pub(super) async fn fetch_gemini_pages(
    client: &Client,
    target: &DiscoveryTarget,
) -> Result<DiscoveredModels, LlmError> {
    let url = endpoint(&target.base_url, "models");
    let mut pages = Pages::new("models");
    let mut page_token: Option<String> = None;
    for page_index in 0..MAX_DISCOVERY_PAGES {
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(token) = page_token.as_deref() {
            query.push(("pageToken", token));
        }
        let raw = get_body(client, &url, target, &query).await?;
        let page = parse_page_body(&raw, "gemini")?;
        if page.get("models").and_then(Value::as_array).is_none() {
            return Err(LlmError::Catalog {
                message: "gemini model list has no `models` array".to_owned(),
            });
        }
        let next = page
            .get("nextPageToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_owned);
        pages.absorb(raw, page)?;
        let Some(token) = next else {
            break;
        };
        page_token = Some(token);
        if page_index + 1 == MAX_DISCOVERY_PAGES {
            tracing::warn!(
                provider = %target.provider_id,
                pages = MAX_DISCOVERY_PAGES,
                "gemini model discovery stopped at the page limit"
            );
        }
    }
    pages.finish(target)
}

struct Pages {
    rows_key: &'static str,
    first_body: Option<String>,
    combined: Option<Value>,
    count: usize,
}

impl Pages {
    fn new(rows_key: &'static str) -> Self {
        Self {
            rows_key,
            first_body: None,
            combined: None,
            count: 0,
        }
    }

    fn absorb(&mut self, raw: String, mut page: Value) -> Result<(), LlmError> {
        if self.first_body.is_none() {
            self.first_body = Some(raw);
        }
        let Some(rows) = page
            .get_mut(self.rows_key)
            .and_then(Value::as_array_mut)
            .map(std::mem::take)
        else {
            return Err(LlmError::Catalog {
                message: format!("model discovery page has no `{}` array", self.rows_key),
            });
        };
        self.count += 1;
        if let Some(first) = self.combined.as_mut() {
            let Some(target_rows) = first.get_mut(self.rows_key).and_then(Value::as_array_mut)
            else {
                return Err(LlmError::Catalog {
                    message: format!(
                        "merged model discovery body lost its `{}` array",
                        self.rows_key
                    ),
                });
            };
            target_rows.extend(rows);
        } else {
            if let Some(object) = page.as_object_mut() {
                object.remove("has_more");
                object.remove("last_id");
                object.remove("nextPageToken");
                object.insert(self.rows_key.to_owned(), Value::Array(rows));
            }
            self.combined = Some(page);
        }
        Ok(())
    }

    fn finish(self, target: &DiscoveryTarget) -> Result<DiscoveredModels, LlmError> {
        let Some(first_body) = self.first_body else {
            return Err(LlmError::Catalog {
                message: "model discovery returned no pages".to_owned(),
            });
        };
        let raw_body = if self.count <= 1 {
            first_body
        } else {
            let Some(combined) = self.combined else {
                return Err(LlmError::Catalog {
                    message: "model discovery lost its merged body".to_owned(),
                });
            };
            serde_json::to_string(&combined).map_err(|error| LlmError::Catalog {
                message: format!("cannot encode merged model discovery body: {error}"),
            })?
        };
        let models = parse_discovery_body(&raw_body, target)?;
        Ok(DiscoveredModels { raw_body, models })
    }
}

fn parse_page_body(body: &str, label: &str) -> Result<Value, LlmError> {
    serde_json::from_str(body).map_err(|error| LlmError::Catalog {
        message: format!("{label} model list is not JSON: {error}"),
    })
}

pub(super) fn endpoint(base_url: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

pub(super) fn anthropic_models_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if has_version_suffix(base) {
        endpoint(base, "models")
    } else {
        endpoint(base, "v1/models")
    }
}

pub(super) fn inference_base_url(target: &DiscoveryTarget) -> String {
    let base = target.base_url.trim_end_matches('/');
    match target.api {
        DiscoveryApi::Anthropic if !has_version_suffix(base) => format!("{base}/v1"),
        _ => base.to_owned(),
    }
}

fn has_version_suffix(base: &str) -> bool {
    let last = base.rsplit('/').next().unwrap_or_default();
    last.len() > 1
        && last.starts_with('v')
        && last[1..]
            .chars()
            .all(|character| character.is_ascii_digit())
}

pub(super) async fn get_body(
    client: &Client,
    url: &str,
    target: &DiscoveryTarget,
    query: &[(&str, &str)],
) -> Result<String, LlmError> {
    let request = build_request(client, url, target, query)?;
    let response = request
        .send()
        .await
        .map_err(|error| LlmError::from(error.without_url()))?;
    let status = response.status();
    let redacted = redact_url(url);
    if !status.is_success() {
        return Err(LlmError::Http {
            status: status.as_u16(),
            message: format!(
                "model discovery for provider `{}` failed at {redacted}",
                target.provider_id,
            ),
            retry_after_ms: None,
        });
    }
    crate::client::read_text_limited(
        response,
        crate::client::MAX_CATALOG_RESPONSE_BYTES,
        &redacted,
    )
    .await
}

fn build_request(
    client: &Client,
    url: &str,
    target: &DiscoveryTarget,
    query: &[(&str, &str)],
) -> Result<RequestBuilder, LlmError> {
    let mut request = client
        .get(url)
        .timeout(FETCH_TIMEOUT)
        .header(ACCEPT, "application/json");
    for (name, value) in &target.extra_headers {
        request = request.header(header_name(name)?, header_value(value)?);
    }
    let mut pairs: Vec<(&str, &str)> = query.to_vec();
    match &target.auth {
        Some(DiscoveryAuth::Bearer(key)) => {
            let value = format!("Bearer {}", key.as_str());
            let header = HeaderValue::from_str(&value).map_err(|_| LlmError::Config {
                message: "discovery credential is not a valid HTTP header value".to_owned(),
            })?;
            request = request.header(AUTHORIZATION, header);
        }
        Some(DiscoveryAuth::Header { name, value }) => {
            request = request.header(header_name(name)?, header_value(value)?);
        }
        Some(DiscoveryAuth::Query { name, value }) => {
            pairs.push((name.as_str(), value.as_str()));
        }
        None => {}
    }
    let auth_is_version = matches!(
        &target.auth,
        Some(DiscoveryAuth::Header { name, .. }) if name.eq_ignore_ascii_case("anthropic-version")
    );
    if target.api == DiscoveryApi::Anthropic
        && !auth_is_version
        && !has_header(&target.extra_headers, "anthropic-version")
    {
        request = request.header("anthropic-version", ANTHROPIC_VERSION);
    }
    if !pairs.is_empty() {
        request = request.query(&pairs);
    }
    Ok(request)
}

fn has_header(headers: &[(String, String)], name: &str) -> bool {
    headers
        .iter()
        .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
}

fn header_name(name: &str) -> Result<HeaderName, LlmError> {
    HeaderName::from_bytes(name.as_bytes()).map_err(|_| LlmError::Config {
        message: format!("model discovery header name `{name}` is invalid"),
    })
}

fn header_value(value: &str) -> Result<HeaderValue, LlmError> {
    HeaderValue::from_str(value).map_err(|_| LlmError::Config {
        message: "model discovery header value is not valid".to_owned(),
    })
}

pub(super) fn redact_url(url: &str) -> String {
    crate::error::redact_url(url)
}

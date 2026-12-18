//! OAuth discovery, authorization URL construction, token exchange, and refresh.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use url::Url;

use crate::config::OAuthConfig;
use crate::error::{McpError, McpResult};

use super::{Discovery, OAuthMetadata, OAuthTokens, ProtectedResourceMetadata};

/// Discovery and token request timeout.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest token lifetime accepted from a token endpoint: 366 days.
const MAX_TOKEN_LIFETIME_SECONDS: u64 = 366 * 24 * 60 * 60;

/// Parameters for building an authorization URL.
#[derive(Debug, Clone)]
pub struct AuthorizationRequest<'a> {
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub state: &'a str,
    pub code_challenge: &'a str,
    pub scope: Option<&'a str>,
    pub resource: Option<&'a str>,
}

/// Builds the authorization-code URL with PKCE and an RFC 8707 resource.
pub fn authorization_url(
    metadata: &OAuthMetadata,
    request: &AuthorizationRequest<'_>,
) -> McpResult<Url> {
    let mut url = Url::parse(&metadata.authorization_endpoint)
        .map_err(|error| McpError::OAuth(format!("invalid authorization_endpoint: {error}")))?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", request.client_id)
            .append_pair("redirect_uri", request.redirect_uri)
            .append_pair("state", request.state)
            .append_pair("code_challenge", request.code_challenge)
            .append_pair("code_challenge_method", "S256");
        if let Some(scope) = request.scope {
            query.append_pair("scope", scope);
        }
        if let Some(resource) = request.resource {
            query.append_pair("resource", resource);
        }
    }
    Ok(url)
}

pub(super) fn http_client() -> McpResult<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("escape-agent/{}", env!("CARGO_PKG_VERSION")))
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|error| McpError::OAuth(error.to_string()))
}

async fn fetch_json<T: DeserializeOwned>(http: &reqwest::Client, url: &Url) -> McpResult<T> {
    let response = http
        .get(url.clone())
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|error| McpError::Network(error.to_string()))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| McpError::Network(error.to_string()))?;
    if !status.is_success() {
        return Err(McpError::OAuth(format!(
            "HTTP {status} fetching {url}: {}",
            body.trim()
        )));
    }
    serde_json::from_str(&body)
        .map_err(|error| McpError::OAuth(format!("invalid metadata at {url}: {error}")))
}

pub(super) fn well_known(base: &Url, suffix: &str) -> Url {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/');
    let target = if path.is_empty() {
        suffix.to_owned()
    } else {
        format!("{suffix}{path}")
    };
    url.set_path(&target);
    url
}

/// Discovers protected-resource and authorization-server metadata.
pub async fn discover(
    http: &reqwest::Client,
    server_url: &Url,
    config: &OAuthConfig,
) -> McpResult<Discovery> {
    if let Some(metadata_url) = config.auth_server_metadata_url.as_deref() {
        let url = Url::parse(metadata_url).map_err(|error| {
            McpError::OAuth(format!("invalid auth_server_metadata_url: {error}"))
        })?;
        let metadata: OAuthMetadata = fetch_json(http, &url).await?;
        return Ok(Discovery {
            resource: ProtectedResourceMetadata {
                resource: resource_identity(server_url),
                authorization_servers: vec![metadata.issuer.clone()],
                scopes_supported: metadata.scopes_supported.clone(),
            },
            authorization_server: metadata,
        });
    }

    let resource = match fetch_protected_resource(http, server_url).await {
        Ok(resource) => resource,
        Err(error) => {
            tracing::debug!(%error, "protected resource metadata unavailable; probing authorization server directly");
            let metadata = fetch_authorization_metadata(http, server_url).await?;
            return Ok(Discovery {
                resource: ProtectedResourceMetadata {
                    resource: resource_identity(server_url),
                    authorization_servers: vec![metadata.issuer.clone()],
                    scopes_supported: metadata.scopes_supported.clone(),
                },
                authorization_server: metadata,
            });
        }
    };
    let issuer = resource.authorization_servers.first().ok_or_else(|| {
        McpError::OAuth("protected resource metadata names no authorization server".to_owned())
    })?;
    let issuer_url = Url::parse(issuer)
        .map_err(|error| McpError::OAuth(format!("invalid authorization server URL: {error}")))?;
    let authorization_server = fetch_authorization_metadata(http, &issuer_url).await?;
    Ok(Discovery {
        resource,
        authorization_server,
    })
}

async fn fetch_protected_resource(
    http: &reqwest::Client,
    server_url: &Url,
) -> McpResult<ProtectedResourceMetadata> {
    let mut candidates = vec![
        well_known(server_url, "/.well-known/oauth-protected-resource"),
        well_known(server_url, "/.well-known/oauth-protected-resource/"),
    ];
    candidates.dedup();
    let mut last = None;
    for candidate in candidates {
        match fetch_json(http, &candidate).await {
            Ok(metadata) => return Ok(metadata),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| McpError::OAuth("no protected resource metadata".to_owned())))
}

async fn fetch_authorization_metadata(
    http: &reqwest::Client,
    issuer: &Url,
) -> McpResult<OAuthMetadata> {
    let mut candidates = vec![
        well_known(issuer, "/.well-known/oauth-authorization-server"),
        well_known(issuer, "/.well-known/openid-configuration"),
    ];
    // OIDC requires the suffix form; RFC 8414 permits insertion before the path.
    let mut root = issuer.clone();
    root.set_query(None);
    root.set_fragment(None);
    root.set_path("/.well-known/oauth-authorization-server");
    candidates.push(root.clone());
    root.set_path("/.well-known/openid-configuration");
    candidates.push(root);
    candidates.dedup();
    let mut last = None;
    for candidate in candidates {
        match fetch_json::<OAuthMetadata>(http, &candidate).await {
            Ok(metadata) => return Ok(metadata),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| McpError::OAuth("no authorization server metadata".to_owned())))
}

pub(super) fn resource_identity(server_url: &Url) -> String {
    let mut url = server_url.clone();
    url.set_fragment(None);
    url.to_string()
}

/// Parameters for exchanging an authorization code.
#[derive(Debug, Clone)]
pub struct CodeExchange<'a> {
    pub token_endpoint: &'a str,
    pub client_id: &'a str,
    pub client_secret: Option<&'a str>,
    pub code: &'a str,
    pub code_verifier: &'a str,
    pub redirect_uri: &'a str,
    pub resource: Option<&'a str>,
}

/// Exchanges an authorization code for tokens.
pub async fn exchange_code(
    http: &reqwest::Client,
    exchange: &CodeExchange<'_>,
) -> McpResult<OAuthTokens> {
    let mut form = vec![
        ("grant_type".to_owned(), "authorization_code".to_owned()),
        ("code".to_owned(), exchange.code.to_owned()),
        ("client_id".to_owned(), exchange.client_id.to_owned()),
        ("redirect_uri".to_owned(), exchange.redirect_uri.to_owned()),
        (
            "code_verifier".to_owned(),
            exchange.code_verifier.to_owned(),
        ),
    ];
    if let Some(secret) = exchange.client_secret {
        form.push(("client_secret".to_owned(), secret.to_owned()));
    }
    if let Some(resource) = exchange.resource {
        form.push(("resource".to_owned(), resource.to_owned()));
    }
    token_request(http, exchange.token_endpoint, &form).await
}

/// Parameters for refreshing an access token.
#[derive(Debug, Clone)]
pub struct Refresh<'a> {
    pub token_endpoint: &'a str,
    pub client_id: &'a str,
    pub client_secret: Option<&'a str>,
    pub refresh_token: &'a str,
    pub resource: Option<&'a str>,
}

/// Refreshes an access token.
pub async fn refresh(http: &reqwest::Client, refresh: &Refresh<'_>) -> McpResult<OAuthTokens> {
    let mut form = vec![
        ("grant_type".to_owned(), "refresh_token".to_owned()),
        ("refresh_token".to_owned(), refresh.refresh_token.to_owned()),
        ("client_id".to_owned(), refresh.client_id.to_owned()),
    ];
    if let Some(secret) = refresh.client_secret {
        form.push(("client_secret".to_owned(), secret.to_owned()));
    }
    if let Some(resource) = refresh.resource {
        form.push(("resource".to_owned(), resource.to_owned()));
    }
    token_request(http, refresh.token_endpoint, &form).await
}

async fn token_request(
    http: &reqwest::Client,
    endpoint: &str,
    form: &[(String, String)],
) -> McpResult<OAuthTokens> {
    let url = Url::parse(endpoint)
        .map_err(|error| McpError::OAuth(format!("invalid token_endpoint: {error}")))?;
    let response = http
        .post(url)
        .header("accept", "application/json")
        .form(form)
        .send()
        .await
        .map_err(|error| McpError::Network(error.to_string()))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| McpError::Network(error.to_string()))?;
    if !status.is_success() {
        let detail = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .get("error_description")
                    .or_else(|| value.get("error"))
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| body.trim().to_owned());
        return Err(McpError::OAuth(format!(
            "token endpoint returned HTTP {status}: {detail}"
        )));
    }
    let tokens: OAuthTokens = serde_json::from_str(&body)
        .map_err(|error| McpError::OAuth(format!("invalid token response: {error}")))?;
    if tokens.access_token.is_empty() {
        return Err(McpError::OAuth(
            "token response has an empty access token".to_owned(),
        ));
    }
    Ok(tokens)
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Converts a token endpoint's `expires_in` into an absolute epoch-millisecond
/// deadline.
///
/// A hostile `expires_in` must not overflow the seconds-to-milliseconds
/// conversion: `try_from` alone rejects only values above `i64::MAX`, so
/// anything above `i64::MAX / 1_000` panicked in debug and wrapped to an
/// already-expired instant in release. The lifetime is clamped to
/// [`MAX_TOKEN_LIFETIME_SECONDS`] and the arithmetic saturates, so the result is
/// always a future deadline.
pub(super) fn expiry_deadline(expires_in: Option<u64>) -> Option<i64> {
    let seconds = expires_in?.min(MAX_TOKEN_LIFETIME_SECONDS);
    let millis = i64::try_from(seconds)
        .unwrap_or(i64::MAX)
        .saturating_mul(1_000);
    Some(now_ms().saturating_add(millis))
}

//! Stateful OAuth session orchestration for one MCP server.

use std::sync::Arc;

use url::Url;

use crate::config::OAuthConfig;
use crate::error::{McpError, McpResult};

use super::client::{expiry_deadline, http_client, now_ms, resource_identity};
use super::{
    Authorization, AuthorizationRequest, CodeExchange, CredentialStore, Discovery, OAuthTokens,
    REFRESH_SKEW_MS, Refresh, StoredCredentials, authorization_url, discover, exchange_code,
    pkce_pair, random_state, refresh,
};

/// OAuth client state for one MCP server.
#[derive(Debug)]
pub struct OAuthSession {
    server: String,
    url: Url,
    config: OAuthConfig,
    store: Arc<dyn CredentialStore>,
    http: reqwest::Client,
}

impl OAuthSession {
    /// Creates a session with a default HTTP client.
    pub fn new(
        server: impl Into<String>,
        url: Url,
        config: OAuthConfig,
        store: Arc<dyn CredentialStore>,
    ) -> McpResult<Self> {
        Ok(Self {
            server: server.into(),
            url,
            config,
            store,
            http: http_client()?,
        })
    }

    /// Uses a caller-provided HTTP client (tests, shared agents).
    #[must_use]
    pub fn with_client(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    /// Discovers metadata for this server.
    pub async fn discover(&self) -> McpResult<Discovery> {
        discover(&self.http, &self.url, &self.config).await
    }

    fn client_id(&self) -> McpResult<&str> {
        self.config.client_id.as_deref().ok_or_else(|| {
            McpError::OAuth(format!(
                "MCP server \"{}\" has no oauth.client_id; dynamic client registration is not implemented",
                self.server
            ))
        })
    }

    /// Discovers metadata, stores a PKCE verifier and returns the URL the host
    /// must open in a browser.
    pub async fn begin(&self, redirect_uri: impl Into<String>) -> McpResult<Authorization> {
        let client_id = self.client_id()?.to_owned();
        let discovery = self.discover().await?;
        let redirect_uri = redirect_uri.into();
        let pkce = pkce_pair();
        let state = random_state();
        let request = AuthorizationRequest {
            client_id: &client_id,
            redirect_uri: &redirect_uri,
            state: &state,
            code_challenge: &pkce.challenge,
            scope: self.config.scope.as_deref(),
            resource: Some(&discovery.resource.resource),
        };
        let url = authorization_url(&discovery.authorization_server, &request)?;
        self.store
            .save(
                &self.server,
                &StoredCredentials {
                    code_verifier: Some(pkce.verifier),
                    state: Some(state.clone()),
                    redirect_uri: Some(redirect_uri),
                    token_endpoint: Some(discovery.authorization_server.token_endpoint.clone()),
                    ..StoredCredentials::default()
                },
            )
            .await?;
        Ok(Authorization { url, state })
    }

    /// Exchanges the authorization code returned by the host's callback.
    pub async fn complete(&self, code: &str) -> McpResult<OAuthTokens> {
        let client_id = self.client_id()?.to_owned();
        let stored = self.store.load(&self.server).await?.ok_or_else(|| {
            McpError::OAuth("authorization was not started for this server".to_owned())
        })?;
        let verifier = stored.code_verifier.clone().ok_or_else(|| {
            McpError::OAuth("missing PKCE code verifier for MCP OAuth flow".to_owned())
        })?;
        let redirect_uri = stored
            .redirect_uri
            .clone()
            .or_else(|| self.config.redirect_uri.clone())
            .ok_or_else(|| McpError::OAuth("missing redirect URI for MCP OAuth flow".to_owned()))?;
        let token_endpoint = match stored.token_endpoint.clone() {
            Some(endpoint) => endpoint,
            None => self.discover().await?.authorization_server.token_endpoint,
        };
        let tokens = exchange_code(
            &self.http,
            &CodeExchange {
                token_endpoint: &token_endpoint,
                client_id: &client_id,
                client_secret: self.config.client_secret.as_deref(),
                code,
                code_verifier: &verifier,
                redirect_uri: &redirect_uri,
                resource: Some(&resource_identity(&self.url)),
            },
        )
        .await?;
        let expires_at = expiry_deadline(tokens.expires_in);
        self.store
            .save(
                &self.server,
                &StoredCredentials {
                    tokens: Some(tokens.clone()),
                    expires_at,
                    token_endpoint: Some(token_endpoint),
                    redirect_uri: Some(redirect_uri),
                    ..StoredCredentials::default()
                },
            )
            .await?;
        Ok(tokens)
    }

    /// Returns a usable bearer token, refreshing shortly before expiry.
    ///
    /// A failed refresh becomes [`McpError::NeedsAuth`]; it never retries in a
    /// loop.
    pub async fn access_token(&self) -> McpResult<String> {
        let stored = self
            .store
            .load(&self.server)
            .await?
            .ok_or_else(|| McpError::NeedsAuth {
                server: self.server.clone(),
                message: "no stored credentials".to_owned(),
            })?;
        let Some(tokens) = stored.tokens.clone() else {
            return Err(McpError::NeedsAuth {
                server: self.server.clone(),
                message: "authorization is required".to_owned(),
            });
        };
        let expiring = stored
            .expires_at
            .is_some_and(|expires| now_ms() + REFRESH_SKEW_MS >= expires);
        if !expiring {
            return Ok(tokens.access_token);
        }
        let client_id = self.client_id()?.to_owned();
        let refresh_token = tokens
            .refresh_token
            .clone()
            .ok_or_else(|| McpError::NeedsAuth {
                server: self.server.clone(),
                message: "access token expired and no refresh token is stored".to_owned(),
            })?;
        let token_endpoint = match stored.token_endpoint.clone() {
            Some(endpoint) => endpoint,
            None => self.discover().await?.authorization_server.token_endpoint,
        };
        let refreshed = refresh(
            &self.http,
            &Refresh {
                token_endpoint: &token_endpoint,
                client_id: &client_id,
                client_secret: self.config.client_secret.as_deref(),
                refresh_token: &refresh_token,
                resource: Some(&resource_identity(&self.url)),
            },
        )
        .await
        .map_err(|error| McpError::NeedsAuth {
            server: self.server.clone(),
            message: format!("MCP authorization expired: {error}"),
        })?;
        let expires_at = expiry_deadline(refreshed.expires_in);
        let merged = OAuthTokens {
            refresh_token: refreshed
                .refresh_token
                .clone()
                .or_else(|| tokens.refresh_token.clone()),
            ..refreshed.clone()
        };
        self.store
            .save(
                &self.server,
                &StoredCredentials {
                    tokens: Some(merged),
                    expires_at,
                    token_endpoint: Some(token_endpoint),
                    redirect_uri: stored.redirect_uri,
                    ..StoredCredentials::default()
                },
            )
            .await?;
        Ok(refreshed.access_token)
    }
}

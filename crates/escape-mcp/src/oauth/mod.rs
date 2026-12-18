//! OAuth 2.1 support for remote MCP servers.
//!
//! Implements protected-resource/authorization-server metadata discovery,
//! PKCE (S256) authorization URLs, code exchange, and refresh. Tokens are
//! persisted through an injected [`CredentialStore`]; this crate never touches
//! a database. The interactive browser/loopback callback is deliberately out
//! of scope: [`OAuthSession::begin`] returns the URL the host opens, and
//! [`OAuthSession::complete`] accepts the returned code.

mod client;
mod session;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::McpResult;

pub use client::{
    AuthorizationRequest, CodeExchange, Refresh, authorization_url, discover, exchange_code,
    refresh,
};
pub use session::OAuthSession;

/// Refresh this long before access-token expiry.
pub const REFRESH_SKEW_MS: i64 = 60_000;

/// RFC 8414 authorization-server metadata (also used for OIDC discovery).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

/// RFC 9728 protected-resource metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    pub resource: String,
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes_supported: Option<Vec<String>>,
}

/// Result of metadata discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub resource: ProtectedResourceMetadata,
    pub authorization_server: OAuthMetadata,
}

/// OAuth token response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    #[serde(default = "default_token_type")]
    pub token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

fn default_token_type() -> String {
    "Bearer".to_owned()
}

/// Credentials persisted per server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCredentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<OAuthTokens>,
    /// Epoch milliseconds; absent means non-expiring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_verifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

/// Injected token persistence (the server wires this to the credential table).
#[async_trait]
pub trait CredentialStore: Send + Sync + std::fmt::Debug {
    /// Loads credentials for a server.
    async fn load(&self, server: &str) -> McpResult<Option<StoredCredentials>>;
    /// Saves credentials for a server.
    async fn save(&self, server: &str, credentials: &StoredCredentials) -> McpResult<()>;
    /// Removes credentials for a server.
    async fn remove(&self, server: &str) -> McpResult<()>;
}

/// In-memory credential store for tests and single-process use.
#[derive(Debug, Default)]
pub struct MemoryCredentialStore {
    entries: Mutex<HashMap<String, StoredCredentials>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl MemoryCredentialStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl CredentialStore for MemoryCredentialStore {
    async fn load(&self, server: &str) -> McpResult<Option<StoredCredentials>> {
        Ok(lock(&self.entries).get(server).cloned())
    }

    async fn save(&self, server: &str, credentials: &StoredCredentials) -> McpResult<()> {
        lock(&self.entries).insert(server.to_owned(), credentials.clone());
        Ok(())
    }

    async fn remove(&self, server: &str) -> McpResult<()> {
        lock(&self.entries).remove(server);
        Ok(())
    }
}

/// PKCE verifier/challenge pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// A fresh PKCE pair using the S256 method.
#[must_use]
pub fn pkce_pair() -> Pkce {
    let verifier = generate_code_verifier();
    let challenge = code_challenge(&verifier);
    Pkce {
        verifier,
        challenge,
    }
}

/// Generates a 43-character base64url verifier from 32 random bytes.
#[must_use]
pub fn generate_code_verifier() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// S256 challenge for a verifier (SHA-256, base64url without padding).
#[must_use]
pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Random OAuth `state` value.
#[must_use]
pub fn random_state() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Result of beginning an interactive authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authorization {
    pub url: Url,
    pub state: String,
}

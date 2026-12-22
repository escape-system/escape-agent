//! Google Cloud Vertex AI endpoint resolution and Application Default Credentials (ADC).
//!
//! Resolves `${GOOGLE_VERTEX_ENDPOINT}`, `${GOOGLE_VERTEX_PROJECT}`, and
//! `${GOOGLE_VERTEX_LOCATION}` catalog URL templates and generates short-lived
//! OAuth 2.0 Bearer tokens via:
//! 1. explicit `GOOGLE_VERTEX_ACCESS_TOKEN`,
//! 2. `service_account` JSON (`GOOGLE_APPLICATION_CREDENTIALS` or standard
//!    `application_default_credentials.json`) signed in pure safe Rust using
//!    `ring::signature::RsaKeyPair`,
//! 3. `authorized_user` JSON refresh-token exchange, or
//! 4. optional metadata endpoint override (`ESCAPE_GCP_METADATA_URL`).

#[cfg(test)]
mod tests;
mod url;

pub use url::{is_vertex_target, resolve_vertex_base_url, resolve_vertex_base_url_with};

use self::url::discover_adc_path;
use crate::error::LlmError;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use reqwest::Client;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const TOKEN_REFRESH_MARGIN_SECS: i64 = 120;

#[derive(Clone, Deserialize)]
#[serde(tag = "type")]
enum AdcFile {
    #[serde(rename = "service_account")]
    ServiceAccount {
        client_email: String,
        private_key: String,
        #[serde(default)]
        token_uri: Option<String>,
    },
    #[serde(rename = "authorized_user")]
    AuthorizedUser {
        client_id: String,
        client_secret: String,
        refresh_token: String,
    },
}

#[derive(Clone)]
struct CachedBearer {
    token: Zeroizing<String>,
    expires_at_epoch_s: i64,
}

impl std::fmt::Debug for CachedBearer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedBearer")
            .field("token", &"<redacted>")
            .field("expires_at_epoch_s", &self.expires_at_epoch_s)
            .finish()
    }
}

/// Thread-safe, zeroizing GCP ADC token provider.
#[derive(Debug, Default)]
pub struct GoogleAdcClient {
    cache: Mutex<BTreeMap<String, CachedBearer>>,
}

impl GoogleAdcClient {
    /// Resolve an `OAuth2` Bearer access token for a Vertex AI request.
    ///
    /// Checks an explicit key/token, `GOOGLE_VERTEX_ACCESS_TOKEN`, explicit JSON
    /// path in `settings`, `GOOGLE_APPLICATION_CREDENTIALS`, standard gcloud ADC
    /// path, and `ESCAPE_GCP_METADATA_URL`.
    pub async fn bearer_token(
        &self,
        http: &Client,
        explicit_credential: Option<&str>,
        settings: &Map<String, Value>,
    ) -> Result<Zeroizing<String>, LlmError> {
        if let Some(raw) = explicit_credential.map(str::trim).filter(|s| !s.is_empty()) {
            // If someone pasted JSON credentials directly as the credential value,
            // treat it as inline ADC JSON; otherwise treat it as a bearer token.
            if raw.starts_with('{') {
                let hash = digest(&SHA256, raw.as_bytes());
                let cache_key = format!("inline:{}", URL_SAFE_NO_PAD.encode(hash.as_ref()));
                return self.token_from_adc_json(http, &cache_key, raw).await;
            }
            return Ok(Zeroizing::new(raw.to_owned()));
        }

        if let Some(env_token) = std::env::var("GOOGLE_VERTEX_ACCESS_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            return Ok(Zeroizing::new(env_token.trim().to_owned()));
        }

        let creds_path = settings
            .get("credentialsPath")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .or_else(discover_adc_path);

        if let Some(path) = creds_path {
            let cache_key = path.to_string_lossy().into_owned();
            if let Some(hit) = self.cached(&cache_key) {
                return Ok(hit);
            }
            let raw = tokio::fs::read_to_string(&path)
                .await
                .map_err(|error| LlmError::Config {
                    message: format!(
                        "failed to read GCP credentials at {}: {error}",
                        path.display()
                    ),
                })?;
            return self.token_from_adc_json(http, &cache_key, &raw).await;
        }

        if let Some(metadata_url) = std::env::var("ESCAPE_GCP_METADATA_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(hit) = self.cached(&metadata_url) {
                return Ok(hit);
            }
            return self.fetch_metadata_token(http, &metadata_url).await;
        }

        Err(LlmError::InvalidRequest {
            message: "Vertex AI authentication requires `GOOGLE_VERTEX_ACCESS_TOKEN`, \
                      `GOOGLE_APPLICATION_CREDENTIALS`, or `gcloud auth application-default login` credentials"
                .to_owned(),
        })
    }

    /// Exchange inline ADC JSON (`service_account` or `authorized_user`) using a cache slot.
    pub async fn token_from_adc_json(
        &self,
        http: &Client,
        cache_key: &str,
        raw_json: &str,
    ) -> Result<Zeroizing<String>, LlmError> {
        if let Some(hit) = self.cached(cache_key) {
            return Ok(hit);
        }
        let parsed: AdcFile = serde_json::from_str(raw_json).map_err(|error| LlmError::Config {
            message: format!("invalid GCP ADC JSON credentials: {error}"),
        })?;
        let bearer = match parsed {
            AdcFile::ServiceAccount {
                client_email,
                private_key,
                token_uri,
            } => {
                let token_uri = token_uri.as_deref().unwrap_or(DEFAULT_TOKEN_URI);
                let private_key = Zeroizing::new(private_key);
                let assertion = build_service_account_jwt(&client_email, token_uri, &private_key)?;
                exchange_jwt_assertion(http, token_uri, &assertion).await?
            }
            AdcFile::AuthorizedUser {
                client_id,
                client_secret,
                refresh_token,
            } => {
                let secret = Zeroizing::new(client_secret);
                let refresh = Zeroizing::new(refresh_token);
                let token_uri = std::env::var("ESCAPE_GCP_TOKEN_URI")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| DEFAULT_TOKEN_URI.to_owned());
                exchange_refresh_token(http, &token_uri, &client_id, &secret, &refresh).await?
            }
        };
        let token = bearer.token.clone();
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(cache_key.to_owned(), bearer);
        }
        Ok(token)
    }

    fn cached(&self, key: &str) -> Option<Zeroizing<String>> {
        let now = now_epoch_s();
        self.cache.lock().ok().and_then(|cache| {
            cache.get(key).and_then(|entry| {
                if entry.expires_at_epoch_s > now + TOKEN_REFRESH_MARGIN_SECS {
                    Some(entry.token.clone())
                } else {
                    None
                }
            })
        })
    }

    async fn fetch_metadata_token(
        &self,
        http: &Client,
        url: &str,
    ) -> Result<Zeroizing<String>, LlmError> {
        let resp = http
            .get(url)
            .header("Metadata-Flavor", "Google")
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(LlmError::from)?;
        if !resp.status().is_success() {
            return Err(LlmError::Http {
                status: resp.status().as_u16(),
                message: "GCE metadata server refused token request".to_owned(),
                retry_after_ms: None,
            });
        }
        let text = crate::client::read_text_limited(
            resp,
            crate::client::MAX_JSON_RESPONSE_BYTES,
            "GCE metadata server",
        )
        .await?;
        let body: TokenResponse =
            serde_json::from_str(&text).map_err(|error| LlmError::Catalog {
                message: format!("invalid GCE metadata token response: {error}"),
            })?;
        let bearer = CachedBearer {
            token: Zeroizing::new(body.access_token),
            expires_at_epoch_s: now_epoch_s() + body.expires_in.unwrap_or(3600),
        };
        let out = bearer.token.clone();
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(url.to_owned(), bearer);
        }
        Ok(out)
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
}

fn build_service_account_jwt(
    client_email: &str,
    token_uri: &str,
    private_key_pem: &Zeroizing<String>,
) -> Result<Zeroizing<String>, LlmError> {
    let der = decode_pkcs8_pem(private_key_pem)?;
    let key_pair = RsaKeyPair::from_pkcs8(&der).map_err(|error| LlmError::Config {
        message: format!("invalid Vertex service-account PKCS#8 private key: {error}"),
    })?;

    let iat = now_epoch_s();
    let exp = iat + 3600;
    let header_b64 = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iss": client_email,
        "scope": CLOUD_PLATFORM_SCOPE,
        "aud": token_uri,
        "iat": iat,
        "exp": exp,
    })
    .to_string();
    let claims_b64 = URL_SAFE_NO_PAD.encode(claims.as_bytes());
    let signing_input = format!("{header_b64}.{claims_b64}");

    let rng = SystemRandom::new();
    let mut sig = vec![0_u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut sig)
        .map_err(|_| LlmError::Config {
            message: "failed to sign Vertex service-account JWT assertion".to_owned(),
        })?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(&sig);
    Ok(Zeroizing::new(format!("{signing_input}.{sig_b64}")))
}

fn decode_pkcs8_pem(pem: &Zeroizing<String>) -> Result<Zeroizing<Vec<u8>>, LlmError> {
    let mut b64 = Zeroizing::new(String::new());
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("-----BEGIN")
            || trimmed.starts_with("-----END")
        {
            continue;
        }
        b64.push_str(trimmed);
    }
    STANDARD
        .decode(b64.as_bytes())
        .map(Zeroizing::new)
        .map_err(|error| LlmError::Config {
            message: format!("invalid PEM base64 in GCP service account key: {error}"),
        })
}

async fn exchange_jwt_assertion(
    http: &Client,
    token_uri: &str,
    assertion: &Zeroizing<String>,
) -> Result<CachedBearer, LlmError> {
    let resp = http
        .post(token_uri)
        .form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", assertion.as_str()),
        ])
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(LlmError::from)?;
    parse_token_response(resp).await
}

async fn exchange_refresh_token(
    http: &Client,
    token_uri: &str,
    client_id: &str,
    client_secret: &Zeroizing<String>,
    refresh_token: &Zeroizing<String>,
) -> Result<CachedBearer, LlmError> {
    let resp = http
        .post(token_uri)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token.as_str()),
        ])
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(LlmError::from)?;
    parse_token_response(resp).await
}

async fn parse_token_response(resp: reqwest::Response) -> Result<CachedBearer, LlmError> {
    let status = resp.status();
    if !status.is_success() {
        let body =
            crate::client::read_text_prefix(resp, crate::client::MAX_JSON_RESPONSE_BYTES).await;
        let safe_body = crate::error::redact_urls(&body);
        return Err(LlmError::Http {
            status: status.as_u16(),
            message: format!("GCP OAuth2 token exchange failed: {safe_body}"),
            retry_after_ms: None,
        });
    }
    let text = crate::client::read_text_limited(
        resp,
        crate::client::MAX_JSON_RESPONSE_BYTES,
        "GCP OAuth2 token endpoint",
    )
    .await?;
    let parsed: TokenResponse = serde_json::from_str(&text).map_err(|error| LlmError::Catalog {
        message: format!("invalid GCP OAuth2 token response: {error}"),
    })?;
    Ok(CachedBearer {
        token: Zeroizing::new(parsed.access_token),
        expires_at_epoch_s: now_epoch_s() + parsed.expires_in.unwrap_or(3600),
    })
}

fn now_epoch_s() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX)
}

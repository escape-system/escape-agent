//! Provider HTTP client: request construction, retries, timeouts, and SSE decoding.
//!
//! Retries happen before the response body is consumed. Once events have been
//! emitted a failed read cannot be replayed without duplicating output, so the
//! stream reports a typed [`LlmEvent::ProviderError`] instead. Dropping the
//! returned stream drops the HTTP body and cancels any in-flight read.

mod stream;
#[cfg(test)]
mod tests;
mod transport;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::Client;

use self::stream::{StreamState, into_llm_stream};
pub(crate) use self::transport::format_error_chain;
use self::transport::{SendTarget, join_url};
use crate::catalog::Protocol;
use crate::error::LlmError;
use crate::event::{LlmRequest, LlmStream, Timeouts, model_supports_request_modalities};
use crate::hook::LlmTransportHook;
use crate::protocols::{self, Decoder};
use crate::quota::ProviderRateLimit;
use crate::rate_limit::{ProviderRateLimiter, RateLimitPolicy};
use crate::retry::RetryPolicy;
use crate::sse::SseParser;
use crate::token::estimate_request_tokens;
use crate::vertex::{GoogleAdcClient, is_vertex_target, resolve_vertex_base_url};

/// Provider transport.
#[derive(Debug, Clone)]
pub struct LlmClient {
    pub(super) http: Client,
    pub(super) http1: Client,
    pub(super) retry: RetryPolicy,
    timeouts: Timeouts,
    hook: Arc<RwLock<Option<Arc<dyn LlmTransportHook>>>>,
    rate_limits: Arc<RwLock<BTreeMap<(String, String), ProviderRateLimit>>>,
    rate_limiter: Arc<ProviderRateLimiter>,
    pub(super) adc: Arc<GoogleAdcClient>,
}

impl LlmClient {
    /// Build a client with the upstream defaults (2s→10s retries, 300s header
    /// timeout, 900s chunk timeout).
    pub fn new() -> Result<Self, LlmError> {
        let http = Client::builder()
            .user_agent(concat!("escape-agent/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(30))
            .tcp_keepalive(Duration::from_secs(30))
            .pool_idle_timeout(Some(Duration::from_secs(30)))
            .http2_keep_alive_interval(Some(Duration::from_secs(30)))
            .http2_keep_alive_timeout(Duration::from_secs(15))
            .http2_keep_alive_while_idle(true)
            .build()
            .map_err(|error| LlmError::Transport {
                message: format_error_chain(&error),
            })?;
        // Fresh HTTP/1.1 fallback client used at most once when a reverse proxy
        // (e.g. Caddy/Go) returns `invalid_request_error: Could not read request body`
        // over a pooled HTTP/2 connection.
        let http1 = Client::builder()
            .user_agent(concat!("escape-agent/", env!("CARGO_PKG_VERSION")))
            .http1_only()
            .connect_timeout(Duration::from_secs(30))
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|error| LlmError::Transport {
                message: format_error_chain(&error),
            })?;
        Ok(Self {
            http,
            http1,
            retry: RetryPolicy::default(),
            timeouts: Timeouts::default(),
            hook: Arc::new(RwLock::new(None)),
            rate_limits: Arc::new(RwLock::new(BTreeMap::new())),
            rate_limiter: Arc::new(ProviderRateLimiter::new()),
            adc: Arc::new(GoogleAdcClient::default()),
        })
    }

    /// Borrow the proactive GCRA rate limiter for this client.
    #[must_use]
    pub fn rate_limiter(&self) -> &Arc<ProviderRateLimiter> {
        &self.rate_limiter
    }

    /// Install a proactive GCRA + spend-velocity policy for `provider`.
    pub fn set_rate_limit_policy(&self, provider: &str, policy: RateLimitPolicy) {
        self.rate_limiter.set_policy(provider, policy);
    }

    /// Install default rate-limit policies declared by `registry` for any provider
    /// that does not already have an explicit policy configured.
    pub fn apply_default_rate_policies(&self, registry: &crate::registry::ProviderRegistry) {
        for desc in registry.list() {
            if let Some(rate) = desc.rate_defaults {
                self.rate_limiter.set_policy_if_unset(&desc.id, rate.into());
            }
        }
    }

    /// Borrow the GCP ADC token cache client.
    #[must_use]
    pub fn adc(&self) -> &Arc<GoogleAdcClient> {
        &self.adc
    }

    /// Borrow the underlying pooled HTTP client for auxiliary requests (e.g. quota probes).
    #[must_use]
    pub fn http_client(&self) -> &Client {
        &self.http
    }

    /// Return the latest HTTP rate-limit header snapshots captured per provider.
    #[must_use]
    pub fn rate_limits(&self) -> Vec<ProviderRateLimit> {
        self.rate_limits
            .read()
            .ok()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Record or update the latest rate-limit header snapshot for a `(provider, credential)` slot.
    pub fn record_rate_limit(&self, snapshot: ProviderRateLimit) {
        if let Ok(mut guard) = self.rate_limits.write() {
            let key = (
                snapshot.provider_id.clone(),
                snapshot.credential_id.clone().unwrap_or_default(),
            );
            guard.insert(key, snapshot);
        }
    }

    #[must_use]
    pub fn with_hook(self, hook: Arc<dyn LlmTransportHook>) -> Self {
        self.set_hook(Some(hook));
        self
    }

    pub fn set_hook(&self, hook: Option<Arc<dyn LlmTransportHook>>) {
        if let Ok(mut slot) = self.hook.write() {
            *slot = hook;
        }
    }

    #[must_use]
    pub fn hook(&self) -> Option<Arc<dyn LlmTransportHook>> {
        self.hook.read().ok().and_then(|slot| slot.clone())
    }

    #[must_use]
    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry = policy;
        self
    }

    #[must_use]
    pub fn with_timeouts(mut self, timeouts: Timeouts) -> Self {
        self.timeouts = timeouts;
        self
    }

    #[must_use]
    pub fn retry_policy(&self) -> &RetryPolicy {
        &self.retry
    }

    /// Start a provider stream. Any connection/HTTP error is retried according to
    /// the policy; once the response headers arrive this returns a stream.
    #[allow(
        clippy::result_large_err,
        reason = "the public API returns the typed LlmError directly rather than boxing it"
    )]
    pub async fn stream(&self, mut request: LlmRequest) -> Result<LlmStream, LlmError> {
        if let Some(hook) = self.hook()
            && hook.handles(&request)
        {
            return hook.stream(request).await;
        }
        if !model_supports_request_modalities(&request.model, &request.messages) {
            return Err(LlmError::InvalidRequest {
                message: format!(
                    "model `{}` supports input modalities {:?}, which does not cover every attachment in this request",
                    request.model.reference, request.model.model.capabilities.input
                ),
            });
        }
        if is_vertex_target(&request.model.provider.id, &request.model.base_url) {
            let settings = request.model.settings();
            request.model.base_url = resolve_vertex_base_url(&request.model.base_url, &settings)?;
        }
        let model = request.model.clone();
        if model.protocol == Protocol::Unsupported {
            return Err(LlmError::UnsupportedProtocol {
                provider: model.provider.id.clone(),
                model: model.model.id.clone(),
                protocol: model
                    .model
                    .package
                    .clone()
                    .or_else(|| Some(model.provider.package.clone()))
                    .filter(|package| !package.is_empty())
                    .unwrap_or_else(|| "unknown".to_string()),
            });
        }
        let wire = protocols::build(&request, model.protocol)?;
        let headers = self.resolve_headers(&request, &model).await?;
        let timeouts = request
            .options
            .timeouts
            .clone()
            .unwrap_or_else(|| self.timeouts.clone());
        let deadline = timeouts.total.map(|total| Instant::now() + total);
        let url = join_url(&model.base_url, &wire.path);
        let body = Bytes::from(serde_json::to_vec(&wire.body).map_err(|error| {
            LlmError::InvalidRequest {
                message: format!("could not encode request body: {error}"),
            }
        })?);
        let est_tokens = u32::try_from(estimate_request_tokens(
            &request.system,
            &request.messages,
            &request.tools,
        ))
        .unwrap_or(u32::MAX);
        let est_cost_usd = model
            .model
            .cost
            .first()
            .map_or(0.0, |c| (f64::from(est_tokens) / 1_000_000.0) * c.input);
        let (media_parts, media_b64_bytes) = count_media_payload(&request.messages);
        let body_bytes = body.len();
        let cred_slot = request
            .options
            .credential_id
            .as_deref()
            .unwrap_or("default");
        let response = self
            .send(
                &url,
                body,
                &headers,
                &timeouts,
                deadline,
                Some(SendTarget {
                    provider_id: &model.provider.id,
                    model_id: &model.model.id,
                    cred_slot,
                    est_tokens,
                    est_cost_usd,
                    credential_id: request.options.credential_id.as_deref(),
                    body_bytes,
                    media_parts,
                    media_b64_bytes,
                }),
            )
            .await?;
        let chunk_timeout = timeouts.chunk;
        let state = StreamState {
            body: Box::pin(response.bytes_stream()),
            parser: SseParser::new(),
            decoder: Decoder::new(model.protocol),
            pending: VecDeque::new(),
            chunk_timeout,
            deadline,
            finished: false,
        };
        Ok(into_llm_stream(state))
    }
}

fn count_media_payload(messages: &[crate::event::LlmMessage]) -> (usize, usize) {
    messages.iter().flat_map(|message| &message.content).fold(
        (0usize, 0usize),
        |(parts, bytes), part| match part {
            crate::event::ContentPart::Image { data, .. }
            | crate::event::ContentPart::Document { data, .. } => {
                (parts + 1, bytes.saturating_add(data.len()))
            }
            _ => (parts, bytes),
        },
    )
}

/// Shared client used by runtimes that clone a handle into each session.
#[derive(Debug, Clone)]
pub struct SharedLlmClient(pub Arc<LlmClient>);

impl SharedLlmClient {
    pub fn new(client: LlmClient) -> Self {
        Self(Arc::new(client))
    }

    /// Borrow the underlying HTTP client pool.
    #[must_use]
    pub fn http_client(&self) -> &Client {
        self.0.http_client()
    }

    /// Return the latest HTTP rate-limit telemetry captured per provider.
    #[must_use]
    pub fn rate_limits(&self) -> Vec<ProviderRateLimit> {
        self.0.rate_limits()
    }
}

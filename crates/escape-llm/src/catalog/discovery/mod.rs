//! Provider-independent automatic model discovery.
//!
//! [`super::refresh`] only knows the two feeds this repository ships with
//! (`opencode-go` and `nous`). Every other provider that publishes a model list
//! currently needs a human to write a `providers.<id>.models` overlay by hand.
//! This module is the generic path: given a [`DiscoveryTarget`] (endpoint shape,
//! base URL, optional credential, optional SDK package) it fetches the
//! provider's model list in its native shape, converts the rows to
//! [`ModelInfo`], and adds only the ids the catalog does not already serve.
//!
//! # Layering
//!
//! Discovery is **additive** and sits below the manual overlay:
//!
//! ```text
//! embedded snapshot < live models.dev feed < discovery < providers overlay < antigravity
//! ```
//!
//! [`apply_discovered_models`] never replaces an existing model and never prunes
//! membership: an entry from the live feed carries richer metadata (prices,
//! variants, canonical route) and must not be downgraded by a bare provider
//! list. Pruning stays an explicit, provider-owned decision in
//! [`super::refresh::apply_provider_models`]. Callers run the config `providers`
//! overlay **after** discovery, so an operator can still override any discovered
//! id.

mod fetch;
mod parsers;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;

use reqwest::Client;
use zeroize::Zeroizing;

use super::Catalog;
use super::refresh::{self, MIN_PLAUSIBLE_PROVIDER_MODELS};
use super::types::ModelInfo;
use crate::error::LlmError;
use fetch::{endpoint, fetch_anthropic_pages, fetch_gemini_pages, get_body};
use parsers::{parse_anthropic, parse_gemini, parse_openai_compatible, parse_openrouter};

/// Maximum number of pages read from a paginated discovery endpoint.
pub const MAX_DISCOVERY_PAGES: usize = 20;

/// SDK package used when an Anthropic target does not name one.
pub const DEFAULT_ANTHROPIC_PACKAGE: &str = "@ai-sdk/anthropic";

/// SDK package used when a Gemini target does not name one.
pub const DEFAULT_GEMINI_PACKAGE: &str = "@ai-sdk/google";

/// SDK package used when an `OpenRouter` target does not name one.
///
/// This is the route models.dev already publishes for `OpenRouter`, so a
/// discovered `OpenRouter` model resolves and synthesizes variants exactly like a
/// feed entry does.
pub const DEFAULT_OPENROUTER_PACKAGE: &str = "@opencode/ai/providers/openrouter";

/// Endpoint shape a provider publishes its model list in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryApi {
    /// OpenAI-compatible `GET /models` (`{"data":[{"id":...}]}`).
    ///
    /// Rows shaped like models.dev v2 records keep their own route, price and
    /// variants; bare rows get a route synthesized from
    /// [`DiscoveryTarget::package`] and [`DiscoveryTarget::base_url`].
    OpenAiCompatible,
    /// `OpenRouter` `GET /models`, which adds prices, modalities and parameters.
    OpenRouter,
    /// Anthropic `GET /v1/models` with `x-api-key` and `anthropic-version`.
    Anthropic,
    /// Gemini `GET /models` with an API key header or `?key=`.
    Gemini,
}

/// One credential for a discovery request.
///
/// `Debug` is redacted on purpose: a discovery target is logged by callers and
/// the value is key material. Nothing in this module formats the value; it only
/// goes into a request header or query parameter.
#[derive(Clone)]
pub enum DiscoveryAuth {
    /// `Authorization: Bearer <key>`.
    Bearer(Zeroizing<String>),
    /// A provider-specific header such as `x-api-key` or `x-goog-api-key`.
    Header {
        name: String,
        value: Zeroizing<String>,
    },
    /// A query parameter such as Gemini's `?key=`.
    Query {
        name: String,
        value: Zeroizing<String>,
    },
}

impl fmt::Debug for DiscoveryAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bearer(_) => formatter.write_str("Bearer(<redacted>)"),
            Self::Header { name, .. } => formatter
                .debug_struct("Header")
                .field("name", name)
                .field("value", &"<redacted>")
                .finish(),
            Self::Query { name, .. } => formatter
                .debug_struct("Query")
                .field("name", name)
                .field("value", &"<redacted>")
                .finish(),
        }
    }
}

/// Everything needed to poll one provider's model list.
#[derive(Debug, Clone)]
pub struct DiscoveryTarget {
    /// Catalog provider id the discovered models belong to.
    pub provider_id: String,
    /// Native endpoint shape.
    pub api: DiscoveryApi,
    /// Inference base URL; discovery appends its own path (`/models`, ...).
    pub base_url: String,
    /// SDK package used to synthesize a route for rows that publish none.
    pub package: Option<String>,
    /// Optional credential.
    pub auth: Option<DiscoveryAuth>,
    /// Extra request headers such as `anthropic-version`.
    pub extra_headers: Vec<(String, String)>,
}

impl DiscoveryTarget {
    /// A target without a package, credential or extra headers.
    #[must_use]
    pub fn new(
        provider_id: impl Into<String>,
        api: DiscoveryApi,
        base_url: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            api,
            base_url: base_url.into(),
            package: None,
            auth: None,
            extra_headers: Vec::new(),
        }
    }

    /// Set the SDK package used to synthesize a route for bare rows.
    #[must_use]
    pub fn with_package(mut self, package: impl Into<String>) -> Self {
        self.package = Some(package.into());
        self
    }

    /// Attach the credential discovery authenticates with.
    #[must_use]
    pub fn with_auth(mut self, auth: DiscoveryAuth) -> Self {
        self.auth = Some(auth);
        self
    }

    /// Add one request header (`anthropic-version`, a proxy header, ...).
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }
}

/// A fetched discovery response and its parsed models.
///
/// `raw_body` is exactly the successful response body for a single-page fetch.
/// A paginated Anthropic/Gemini listing is cached as one normalized body with
/// every page's rows merged, so re-parsing it with [`parse_discovery_body`]
/// reproduces the same models.
#[derive(Debug, Clone)]
pub struct DiscoveredModels {
    pub raw_body: String,
    pub models: Vec<ModelInfo>,
}

/// What [`apply_discovered_models`] changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiscoveryApplied {
    /// Ids the catalog did not serve and now does.
    pub added: usize,
    /// Ids the catalog already served; left untouched.
    pub skipped_existing: usize,
}

/// Fetch a provider's model list in its native shape.
///
/// Every failure (transport, HTTP status, malformed body, empty list) is an
/// error; the caller keeps serving its current catalog. Credentials travel only
/// in headers or query parameters and never appear in an error message or a log
/// line: transport errors are stripped of their URL, and the URL echoed in an
/// HTTP error is truncated at `?` so a query credential cannot leak.
pub async fn fetch_discovery(
    client: &Client,
    target: &DiscoveryTarget,
) -> Result<DiscoveredModels, LlmError> {
    let discovered = match target.api {
        DiscoveryApi::OpenAiCompatible | DiscoveryApi::OpenRouter => {
            let url = endpoint(&target.base_url, "models");
            let raw_body = get_body(client, &url, target, &[]).await?;
            let models = parse_discovery_body(&raw_body, target)?;
            DiscoveredModels { raw_body, models }
        }
        DiscoveryApi::Anthropic => fetch_anthropic_pages(client, target).await?,
        DiscoveryApi::Gemini => fetch_gemini_pages(client, target).await?,
    };
    if !is_plausible_discovery(discovered.models.len()) {
        return Err(LlmError::Catalog {
            message: format!(
                "provider `{}` model discovery returned {} models (< {MIN_PLAUSIBLE_PROVIDER_MODELS})",
                target.provider_id,
                discovered.models.len()
            ),
        });
    }
    Ok(discovered)
}

/// Parse a discovery body that was fetched earlier (or read from a cache).
///
/// The target supplies the provider id, base URL and route package; the body is
/// parsed without touching the network. A body with no usable model is an error,
/// not an empty result.
pub fn parse_discovery_body(
    body: &str,
    target: &DiscoveryTarget,
) -> Result<Vec<ModelInfo>, LlmError> {
    match target.api {
        DiscoveryApi::OpenAiCompatible => parse_openai_compatible(body, target),
        DiscoveryApi::OpenRouter => parse_openrouter(body, target),
        DiscoveryApi::Anthropic => parse_anthropic(body, target),
        DiscoveryApi::Gemini => parse_gemini(body, target),
    }
}

/// Add discovered models the catalog does not already serve.
///
/// Existing ids are left exactly as they are, so a bare provider list can never
/// downgrade a richer models.dev entry (price band, variants, route). Nothing is
/// removed: discovery has no membership authority, unlike
/// [`super::refresh::apply_provider_models`]. Models whose `provider_id` does not
/// match `provider_id` are skipped rather than attached to the wrong provider.
pub fn apply_discovered_models(
    catalog: &mut Catalog,
    provider_id: &str,
    models: Vec<ModelInfo>,
) -> DiscoveryApplied {
    let mut applied = DiscoveryApplied::default();
    let mut additions = Vec::new();
    for model in models {
        if model.provider_id != provider_id {
            tracing::warn!(
                provider = provider_id,
                model = %model.id,
                model_provider = %model.provider_id,
                "discovered model targets another provider; skipping"
            );
            continue;
        }
        if catalog.model(provider_id, &model.id).is_some() {
            applied.skipped_existing += 1;
            continue;
        }
        applied.added += 1;
        additions.push(model);
    }
    catalog.upsert_provider_models(additions);
    applied
}

/// Whether a fetched discovery list is worth applying at all.
///
/// The flat floor is [`MIN_PLAUSIBLE_PROVIDER_MODELS`]: an empty body is a bad
/// response, not a provider decision. Discovery is additive, so no relative
/// membership gate is needed here.
pub fn is_plausible_discovery(fetched: usize) -> bool {
    fetched >= MIN_PLAUSIBLE_PROVIDER_MODELS
}

/// Where a provider's fetched model list is cached between runs.
///
/// The provider id becomes a file-name slug: only `[a-z0-9._-]` characters are
/// kept and every other character becomes `-` (`a/b` -> `a-b`), so an id can
/// never escape the data directory. An empty id falls back to `provider`. The
/// directory follows the same precedence as the catalog cache
/// (`ESCAPE_DATA_DIR`, `XDG_DATA_HOME`, `HOME`, Windows `LOCALAPPDATA`,
/// Windows `USERPROFILE`).
pub fn discovery_cache_path(provider_id: &str) -> PathBuf {
    let slug = sanitize_provider_slug(provider_id);
    refresh::data_cache_path(None, &format!("{slug}-models-cache.json"))
}

/// Discovery cache path scoped to both `provider_id` and `base_url` so
/// changing a provider's custom endpoint never reuses models cached from an old URL.
pub fn discovery_cache_path_for(provider_id: &str, base_url: &str) -> PathBuf {
    let slug = sanitize_provider_slug(provider_id);
    let normalized = base_url.trim().trim_end_matches('/');
    let digest = ring::digest::digest(&ring::digest::SHA256, normalized.as_bytes());
    let mut hash = String::with_capacity(8);
    for byte in digest.as_ref().iter().take(4) {
        use std::fmt::Write as _;
        let _ = write!(hash, "{byte:02x}");
    }
    refresh::data_cache_path(None, &format!("{slug}-{hash}-models-cache.json"))
}

pub(super) fn sanitize_provider_slug(provider_id: &str) -> String {
    let slug: String = provider_id
        .chars()
        .map(|character| {
            if character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '_' | '-')
            {
                character
            } else {
                '-'
            }
        })
        .collect();
    if slug.is_empty() {
        "provider".to_owned()
    } else {
        slug
    }
}

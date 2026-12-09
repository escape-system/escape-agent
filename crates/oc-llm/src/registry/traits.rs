//! Core plugin traits and declarative descriptors for modular LLM providers.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde_json::Value;

use crate::catalog::Catalog;
use crate::catalog::discovery::DiscoveryApi;
use crate::catalog::variants::ReasoningSupport;
use crate::quota::QuotaCapability;
use crate::rate_limit::RateLimitPolicy;
use crate::{ModelInfo, Protocol, Variant};

/// Credential placement for dynamic provider `/models` discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryAuthKind {
    /// Standard `Authorization: Bearer <secret>` header.
    Bearer,
    /// Custom request header such as `x-api-key`.
    Header(String),
    /// URL query parameter such as `key`.
    Query(String),
}

impl DiscoveryAuthKind {
    /// Construct a custom header auth descriptor.
    #[must_use]
    pub fn header(name: impl Into<String>) -> Self {
        Self::Header(name.into())
    }

    /// Construct a URL query-parameter auth descriptor.
    #[must_use]
    pub fn query(name: impl Into<String>) -> Self {
        Self::Query(name.into())
    }
}

/// Declarative endpoint configuration for dynamic provider model discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryEndpointSpec {
    pub api: DiscoveryApi,
    pub base_url: String,
    pub package: Option<String>,
    pub auth: DiscoveryAuthKind,
    pub extra_headers: Vec<(String, String)>,
    pub min_refresh_interval_ms: u64,
}

/// Default proactive rate-limit thresholds registered for a provider.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProviderRateDefaults {
    pub rpm: u32,
    pub tpm: u32,
    pub spend_cap_10m_usd: Option<f64>,
    pub max_concurrent: Option<usize>,
}

impl From<ProviderRateDefaults> for RateLimitPolicy {
    fn from(value: ProviderRateDefaults) -> Self {
        let mut policy = Self::new(value.rpm, value.tpm, value.spend_cap_10m_usd);
        policy.max_concurrent = value.max_concurrent;
        policy
    }
}

/// Supported authentication method kind surfaced in integration descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationAuthKind {
    Key,
    Env,
    OAuth,
}

/// Auth descriptor entry for one provider integration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationAuthSpec {
    pub kind: IntegrationAuthKind,
    pub label: String,
    pub env_var: Option<String>,
}

impl IntegrationAuthSpec {
    /// API-key integration auth option.
    #[must_use]
    pub fn key(label: impl Into<String>) -> Self {
        Self {
            kind: IntegrationAuthKind::Key,
            label: label.into(),
            env_var: None,
        }
    }

    /// Environment-variable auth option.
    #[must_use]
    pub fn env(label: impl Into<String>, env_var: impl Into<String>) -> Self {
        Self {
            kind: IntegrationAuthKind::Env,
            label: label.into(),
            env_var: Some(env_var.into()),
        }
    }

    /// OAuth auth option.
    #[must_use]
    pub fn oauth(label: impl Into<String>) -> Self {
        Self {
            kind: IntegrationAuthKind::OAuth,
            label: label.into(),
            env_var: None,
        }
    }
}

/// Canonical, provider-owned metadata registered in [`crate::registry::ProviderRegistry`].
#[derive(Debug, Clone)]
pub struct ProviderDescriptor {
    pub id: String,
    pub display_name: String,
    pub canonical: Option<String>,
    pub aliases: Vec<String>,
    pub default_package: Option<String>,
    pub default_base_url: Option<String>,
    pub env_vars: Vec<String>,
    pub subscription_partners: Vec<String>,
    pub discovery: Option<DiscoveryEndpointSpec>,
    pub quota: (QuotaCapability, Option<String>),
    pub rate_defaults: Option<ProviderRateDefaults>,
    pub integration_methods: Vec<IntegrationAuthSpec>,
    pub builtin_catalog_owner: bool,
    pub tos_safe: bool,
    pub control_plane_route: Option<String>,
    pub metadata: BTreeMap<String, Value>,
}

impl ProviderDescriptor {
    /// Construct a minimal descriptor with defaults; refine via builder helpers.
    #[must_use]
    pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            canonical: None,
            aliases: Vec::new(),
            default_package: None,
            default_base_url: None,
            env_vars: Vec::new(),
            subscription_partners: Vec::new(),
            discovery: None,
            quota: (QuotaCapability::RateLimitHeadersOnly, None),
            rate_defaults: None,
            integration_methods: Vec::new(),
            builtin_catalog_owner: false,
            tos_safe: true,
            control_plane_route: None,
            metadata: BTreeMap::new(),
        }
    }

    /// Attach known alternative provider identifiers (normalized case-insensitively).
    #[must_use]
    pub fn with_aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases = aliases.into_iter().map(Into::into).collect();
        self
    }

    /// Set the default SDK package and inference base URL.
    #[must_use]
    pub fn with_route(
        mut self,
        package: impl Into<String>,
        base_url: Option<impl Into<String>>,
    ) -> Self {
        self.default_package = Some(package.into());
        self.default_base_url = base_url.map(Into::into);
        self
    }

    /// Declare environment variables that activate or authenticate this provider.
    #[must_use]
    pub fn with_env<I, S>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.env_vars = vars.into_iter().map(Into::into).collect();
        self
    }

    /// Declare partnered subscription provider ids that share credentials/feeds.
    #[must_use]
    pub fn with_subscription_partners<I, S>(mut self, partners: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.subscription_partners = partners.into_iter().map(Into::into).collect();
        self
    }

    /// Attach dynamic `/models` discovery metadata.
    #[must_use]
    pub fn with_discovery(mut self, spec: DiscoveryEndpointSpec) -> Self {
        self.discovery = Some(spec);
        self
    }

    /// Attach quota reporting capability and optional note.
    #[must_use]
    pub fn with_quota(
        mut self,
        capability: QuotaCapability,
        note: Option<impl Into<String>>,
    ) -> Self {
        self.quota = (capability, note.map(Into::into));
        self
    }

    /// Attach default proactive rate limits.
    #[must_use]
    pub fn with_rate_defaults(mut self, defaults: ProviderRateDefaults) -> Self {
        self.rate_defaults = Some(defaults);
        self
    }

    /// Attach integration UI auth methods.
    #[must_use]
    pub fn with_integration_methods(mut self, methods: Vec<IntegrationAuthSpec>) -> Self {
        self.integration_methods = methods;
        self
    }

    /// Mark whether this provider owns built-in offline catalog models.
    #[must_use]
    pub fn with_builtin_catalog_owner(mut self, owns: bool) -> Self {
        self.builtin_catalog_owner = owns;
        self
    }

    /// Mark `ToS` safety and optional dedicated control-plane route.
    #[must_use]
    pub fn with_control_plane(mut self, tos_safe: bool, route: Option<impl Into<String>>) -> Self {
        self.tos_safe = tos_safe;
        self.control_plane_route = route.map(Into::into);
        self
    }

    /// Attach structured metadata keys exposed to downstream control-plane registries.
    #[must_use]
    pub fn with_metadata(mut self, key: impl Into<String>, value: Value) -> Self {
        self.metadata.insert(key.into(), value);
        self
    }
}

/// Pluggable reasoning/thinking variant synthesizer for a wire or provider dialect.
pub trait ReasoningDialect: Send + Sync {
    /// Stable dialect identifier (for example `"anthropic"`, `"gemini"`, `"openrouter"`).
    fn id(&self) -> &str;

    /// Synthesize provider/model-specific request variants for `support`.
    fn synthesize_variants(
        &self,
        model: &ModelInfo,
        package: &str,
        protocol: Protocol,
        support: &ReasoningSupport,
    ) -> Vec<Variant>;
}

/// Modular catalog overlay step executed by [`crate::registry::CatalogPipeline`].
pub trait CatalogOverlay: Send + Sync {
    /// Stable overlay name for diagnostics.
    fn id(&self) -> &str;

    /// Mutate `catalog` deterministically.
    fn apply(&self, catalog: &mut Catalog);
}

/// Closure/function-pointer adapter implementing [`CatalogOverlay`].
pub struct FnCatalogOverlay<F> {
    id: String,
    apply_fn: F,
}

impl<F> FnCatalogOverlay<F>
where
    F: Fn(&mut Catalog) + Send + Sync,
{
    /// Wrap a stateless closure as a named catalog overlay.
    #[must_use]
    pub fn new(id: impl Into<String>, apply_fn: F) -> Self {
        Self {
            id: id.into(),
            apply_fn,
        }
    }
}

impl<F> fmt::Debug for FnCatalogOverlay<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnCatalogOverlay")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl<F> CatalogOverlay for FnCatalogOverlay<F>
where
    F: Fn(&mut Catalog) + Send + Sync,
{
    fn id(&self) -> &str {
        &self.id
    }

    fn apply(&self, catalog: &mut Catalog) {
        (self.apply_fn)(catalog);
    }
}

/// Complete provider plugin unit registered into [`crate::registry::ProviderRegistry`].
pub trait ProviderPlugin: Send + Sync {
    /// Declarative metadata for discovery, auth, quotas, and rate limiting.
    fn descriptor(&self) -> &ProviderDescriptor;

    /// Optional custom reasoning dialect associated with this provider.
    fn dialect(&self) -> Option<&dyn ReasoningDialect> {
        None
    }

    /// Optional catalog overlay contributed by this plugin during pipeline build.
    fn apply_overlay(&self, _catalog: &mut Catalog) {}
}

/// Simple descriptor + optional overlay plugin implementation.
#[derive(Clone)]
pub struct DescriptorPlugin {
    descriptor: ProviderDescriptor,
    dialect: Option<Arc<dyn ReasoningDialect>>,
    overlay: Option<Arc<dyn CatalogOverlay>>,
}

impl DescriptorPlugin {
    /// Wrap a declarative [`ProviderDescriptor`] into a [`ProviderPlugin`].
    #[must_use]
    pub fn new(descriptor: ProviderDescriptor) -> Self {
        Self {
            descriptor,
            dialect: None,
            overlay: None,
        }
    }

    /// Attach a custom reasoning dialect to this plugin.
    #[must_use]
    pub fn with_dialect(mut self, dialect: Arc<dyn ReasoningDialect>) -> Self {
        self.dialect = Some(dialect);
        self
    }

    /// Attach a custom catalog overlay to this plugin.
    #[must_use]
    pub fn with_overlay(mut self, overlay: Arc<dyn CatalogOverlay>) -> Self {
        self.overlay = Some(overlay);
        self
    }
}

impl fmt::Debug for DescriptorPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DescriptorPlugin")
            .field("id", &self.descriptor.id)
            .field("has_dialect", &self.dialect.is_some())
            .field("has_overlay", &self.overlay.is_some())
            .finish()
    }
}

impl ProviderPlugin for DescriptorPlugin {
    fn descriptor(&self) -> &ProviderDescriptor {
        &self.descriptor
    }

    fn dialect(&self) -> Option<&dyn ReasoningDialect> {
        self.dialect.as_deref()
    }

    fn apply_overlay(&self, catalog: &mut Catalog) {
        if let Some(overlay) = &self.overlay {
            overlay.apply(catalog);
        }
    }
}

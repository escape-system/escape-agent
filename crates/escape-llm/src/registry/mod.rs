//! Modular, plugin-driven provider registry and catalog assembly pipeline.

pub mod builtins;
pub mod dialects;
pub mod inference;
pub mod pipeline;
pub mod traits;

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, LazyLock};

use crate::catalog::Catalog;
use crate::quota::QuotaCapability;
use crate::rate_limit::RateLimitPolicy;
use crate::{ModelInfo, Protocol, Variant};

pub use crate::catalog::variants::ReasoningSupport;
pub use builtins::builtin_plugins;
pub use dialects::DialectRegistry;
pub use inference::{infer_discovered_variants, infer_reasoning_support};
pub use pipeline::CatalogPipeline;
pub use traits::{
    CatalogOverlay, DescriptorPlugin, DiscoveryAuthKind, DiscoveryEndpointSpec, FnCatalogOverlay,
    IntegrationAuthKind, IntegrationAuthSpec, ProviderDescriptor, ProviderPlugin,
    ProviderRateDefaults, ReasoningDialect,
};

static BUILTIN_REGISTRY: LazyLock<ProviderRegistry> = LazyLock::new(ProviderRegistry::builtin);

/// Process-wide immutable view of built-in provider plugins, aliases, and reasoning dialects.
#[must_use]
pub fn builtin_registry() -> &'static ProviderRegistry {
    &BUILTIN_REGISTRY
}

/// Central registry of modular [`ProviderPlugin`]s, alias resolution, dialects, and catalog overlays.
#[derive(Clone, Default)]
pub struct ProviderRegistry {
    order: Vec<String>,
    plugins: HashMap<String, Arc<dyn ProviderPlugin>>,
    alias_index: HashMap<String, String>,
    dialects: DialectRegistry,
    overlays: Vec<Arc<dyn CatalogOverlay>>,
}

impl fmt::Debug for ProviderRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderRegistry")
            .field("providers", &self.order.len())
            .field("dialects", &self.dialects)
            .field("overlays", &self.overlays.len())
            .finish_non_exhaustive()
    }
}

impl ProviderRegistry {
    /// Empty registry with no pre-registered providers (still includes default dialect rules).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            order: Vec::new(),
            plugins: HashMap::new(),
            alias_index: HashMap::new(),
            dialects: DialectRegistry::builtin(),
            overlays: Vec::new(),
        }
    }

    /// Registry populated with all built-in provider plugins and reasoning dialects.
    #[must_use]
    pub fn builtin() -> Self {
        let mut reg = Self::empty();
        for plugin in builtin_plugins() {
            reg.register(plugin);
        }
        reg
    }

    /// Register or replace a [`ProviderPlugin`]. Aliases and optional custom dialects are indexed automatically.
    pub fn register(&mut self, plugin: Arc<dyn ProviderPlugin>) {
        let id = plugin.descriptor().id.to_ascii_lowercase();
        if !self.plugins.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.alias_index.insert(id.clone(), id.clone());
        if let Some(canonical) = &plugin.descriptor().canonical {
            self.alias_index
                .insert(canonical.to_ascii_lowercase(), id.clone());
        }
        for alias in &plugin.descriptor().aliases {
            self.alias_index
                .insert(alias.to_ascii_lowercase(), id.clone());
        }
        if let Some(dialect) = plugin.dialect() {
            let owned_id = id.clone();
            // Keep reference via Arc adapter when custom plugin carries its own dialect.
            self.dialects.register_provider_dialect(
                owned_id,
                Arc::new(PluginDialectAdapter {
                    plugin: Arc::clone(&plugin),
                    dialect_id: dialect.id().to_owned(),
                }),
            );
        }
        self.plugins.insert(id, plugin);
    }

    /// Register a standalone [`CatalogOverlay`] executed in order by [`CatalogPipeline`].
    pub fn register_overlay(&mut self, overlay: Arc<dyn CatalogOverlay>) {
        self.overlays.push(overlay);
    }

    /// Access the modular [`DialectRegistry`] (for querying or extending dialects).
    #[must_use]
    pub fn dialects(&self) -> &DialectRegistry {
        &self.dialects
    }

    /// Mutably access the [`DialectRegistry`].
    pub fn dialects_mut(&mut self) -> &mut DialectRegistry {
        &mut self.dialects
    }

    /// Resolve `id_or_alias` to the registered canonical provider id, or return the input unchanged.
    #[must_use]
    pub fn canonical_id<'a>(&'a self, id_or_alias: &'a str) -> &'a str {
        let lower = id_or_alias.to_ascii_lowercase();
        self.alias_index
            .get(&lower)
            .and_then(|canonical| self.plugins.get(canonical))
            .map_or(id_or_alias, |plugin| plugin.descriptor().id.as_str())
    }

    /// Look up a registered [`ProviderPlugin`] by id or alias.
    #[must_use]
    pub fn get(&self, id_or_alias: &str) -> Option<&dyn ProviderPlugin> {
        let lower = id_or_alias.to_ascii_lowercase();
        let key = self.alias_index.get(&lower).unwrap_or(&lower);
        self.plugins.get(key).map(Arc::as_ref)
    }

    /// Look up a registered [`ProviderDescriptor`] by id or alias.
    #[must_use]
    pub fn descriptor(&self, id_or_alias: &str) -> Option<&ProviderDescriptor> {
        self.get(id_or_alias).map(ProviderPlugin::descriptor)
    }

    /// Ordered list of registered provider descriptors.
    #[must_use]
    pub fn list(&self) -> Vec<&ProviderDescriptor> {
        self.order
            .iter()
            .filter_map(|id| self.plugins.get(id).map(|p| p.descriptor()))
            .collect()
    }

    /// Subscription partner ids associated with `provider_id` (bidirectional when both declare or match).
    #[must_use]
    pub fn subscription_partners(&self, provider_id: &str) -> Vec<&str> {
        let canonical = self.canonical_id(provider_id).to_ascii_lowercase();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        if let Some(desc) = self.descriptor(&canonical) {
            for partner in &desc.subscription_partners {
                let p = partner.as_str();
                if p != desc.id && seen.insert(p.to_ascii_lowercase()) {
                    out.push(p);
                }
            }
        }
        // Also collect reverse partnership declarations (symmetric partner discovery).
        for desc in self.list() {
            if desc.id.eq_ignore_ascii_case(&canonical) {
                continue;
            }
            if desc
                .subscription_partners
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&canonical))
                && seen.insert(desc.id.to_ascii_lowercase())
            {
                out.push(desc.id.as_str());
            }
        }
        out
    }

    /// Quota capability declared for `provider_id`.
    #[must_use]
    pub fn quota_capability(&self, provider_id: &str) -> (QuotaCapability, Option<&str>) {
        self.descriptor(provider_id)
            .map_or((QuotaCapability::RateLimitHeadersOnly, None), |d| {
                (d.quota.0, d.quota.1.as_deref())
            })
    }

    /// Default proactive rate-limit policy for `provider_id`, if registered.
    #[must_use]
    pub fn rate_policy(&self, provider_id: &str) -> Option<RateLimitPolicy> {
        self.descriptor(provider_id)
            .and_then(|d| d.rate_defaults)
            .map(Into::into)
    }

    /// Discovery endpoint descriptor for `provider_id`, if registered.
    #[must_use]
    pub fn discovery_spec(&self, provider_id: &str) -> Option<&DiscoveryEndpointSpec> {
        self.descriptor(provider_id)
            .and_then(|d| d.discovery.as_ref())
    }

    /// Synthesize reasoning variants via [`DialectRegistry`].
    #[must_use]
    pub fn synthesize_variants(
        &self,
        model: &ModelInfo,
        package: &str,
        protocol: Protocol,
        support: &ReasoningSupport,
    ) -> Vec<Variant> {
        self.dialects
            .synthesize_variants(model, package, protocol, support)
    }

    /// Infer and attach variants to `model` when none were explicitly specified.
    pub fn infer_and_synthesize_variants(
        &self,
        model: &mut ModelInfo,
        default_package: Option<&str>,
    ) {
        infer_discovered_variants(self, model, default_package);
    }

    /// Apply every registered plugin overlay and standalone [`CatalogOverlay`] in registration order.
    pub fn apply_overlays(&self, catalog: &mut Catalog) {
        self.apply_overlays_excluding(catalog, &[]);
    }

    pub(crate) fn apply_overlays_excluding(&self, catalog: &mut Catalog, exclude_ids: &[&str]) {
        for id in &self.order {
            if let Some(plugin) = self.plugins.get(id)
                && !exclude_ids.contains(&plugin.descriptor().id.as_str())
            {
                plugin.apply_overlay(catalog);
            }
        }
        for overlay in &self.overlays {
            if !exclude_ids.contains(&overlay.id()) {
                overlay.apply(catalog);
            }
        }
    }
}

struct PluginDialectAdapter {
    plugin: Arc<dyn ProviderPlugin>,
    dialect_id: String,
}

impl ReasoningDialect for PluginDialectAdapter {
    fn id(&self) -> &str {
        &self.dialect_id
    }

    fn synthesize_variants(
        &self,
        model: &ModelInfo,
        package: &str,
        protocol: Protocol,
        support: &ReasoningSupport,
    ) -> Vec<Variant> {
        self.plugin
            .dialect()
            .map(|dialect| dialect.synthesize_variants(model, package, protocol, support))
            .unwrap_or_default()
    }
}

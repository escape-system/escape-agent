//! Unified catalog assembly pipeline shared across CLI bootstrap, daemon refresh, and HTTP refresh.

use std::fmt;

use serde_json::Value;

use crate::catalog::Catalog;
use crate::catalog::discovery::{DiscoveryApplied, apply_discovered_models};
use crate::catalog::refresh::{apply_builtin_providers, apply_provider_models};
use crate::error::LlmError;
use crate::{ModelInfo, PriceOverrideMap};

use super::ProviderRegistry;
use super::inference::infer_discovered_variants;
use super::traits::CatalogOverlay;

/// Deterministic builder executing catalog construction in canonical layer order:
///
/// 1. Base snapshot (embedded, cached, or live parsed catalog)
/// 2. Built-in frontier & provider definitions (e.g. `nous`, frontier Gemini/Vertex)
/// 3. Registered [`ProviderPlugin`] and standalone [`CatalogOverlay`] instances
/// 4. Live subscription provider model lists (e.g. `opencode-go`, `nous`)
/// 5. Discovered `/models` lists (with automatic variant inference)
/// 6. Explicit caller overlays (e.g. `antigravity`, `antigravity-acp`)
/// 7. User `providers` config overlay
/// 8. User `models.pricing` overrides
pub struct CatalogPipeline<'a> {
    registry: &'a ProviderRegistry,
    base: Option<Catalog>,
    include_builtins: bool,
    provider_models: Vec<(String, Vec<ModelInfo>)>,
    discovered: Vec<(String, Vec<ModelInfo>)>,
    extra_overlays: Vec<ArcOverlay>,
    user_config: Option<&'a Value>,
    price_overrides: Option<&'a PriceOverrideMap>,
}

impl fmt::Debug for CatalogPipeline<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogPipeline")
            .field("has_base", &self.base.is_some())
            .field("include_builtins", &self.include_builtins)
            .field("provider_models", &self.provider_models.len())
            .field("discovered", &self.discovered.len())
            .field("extra_overlays", &self.extra_overlays.len())
            .finish_non_exhaustive()
    }
}

type ArcOverlay = std::sync::Arc<dyn CatalogOverlay>;

impl<'a> CatalogPipeline<'a> {
    /// Start a catalog pipeline backed by `registry`.
    #[must_use]
    pub fn new(registry: &'a ProviderRegistry) -> Self {
        Self {
            registry,
            base: None,
            include_builtins: true,
            provider_models: Vec::new(),
            discovered: Vec::new(),
            extra_overlays: Vec::new(),
            user_config: None,
            price_overrides: None,
        }
    }

    /// Supply the initial base catalog (live/cached snapshot or [`Catalog::embedded`]).
    #[must_use]
    pub fn with_base(mut self, base: Catalog) -> Self {
        self.base = Some(base);
        self
    }

    /// Toggle whether built-in frontier models (`google`, `google-vertex`, `nous`) are applied.
    #[must_use]
    pub fn with_builtins(mut self, include: bool) -> Self {
        self.include_builtins = include;
        self
    }

    /// Queue an authoritative provider model list (e.g. `opencode-go` or `nous`).
    #[must_use]
    pub fn with_provider_models(
        mut self,
        provider_id: impl Into<String>,
        models: Vec<ModelInfo>,
    ) -> Self {
        self.provider_models.push((provider_id.into(), models));
        self
    }

    /// Queue dynamically discovered `/models` entries (variant inference runs automatically).
    #[must_use]
    pub fn with_discovered_models(
        mut self,
        provider_id: impl Into<String>,
        models: Vec<ModelInfo>,
    ) -> Self {
        self.discovered.push((provider_id.into(), models));
        self
    }

    /// Queue an extra host-supplied catalog overlay (such as Antigravity or ACP pool).
    #[must_use]
    pub fn with_overlay(mut self, overlay: std::sync::Arc<dyn CatalogOverlay>) -> Self {
        self.extra_overlays.push(overlay);
        self
    }

    /// Queue a user `providers` config overlay.
    #[must_use]
    pub fn with_user_config(mut self, providers: &'a Value) -> Self {
        self.user_config = Some(providers);
        self
    }

    /// Queue user `models.pricing` price overrides.
    #[must_use]
    pub fn with_price_overrides(mut self, overrides: &'a PriceOverrideMap) -> Self {
        self.price_overrides = Some(overrides);
        self
    }

    /// Apply discovered models onto an existing [`Catalog`], inferring reasoning variants first.
    pub fn apply_discovered_into(
        registry: &ProviderRegistry,
        catalog: &mut Catalog,
        provider_id: &str,
        mut models: Vec<ModelInfo>,
    ) -> DiscoveryApplied {
        let default_pkg = registry
            .descriptor(provider_id)
            .and_then(|desc| desc.default_package.as_deref());
        for model in &mut models {
            infer_discovered_variants(registry, model, default_pkg);
        }
        apply_discovered_models(catalog, provider_id, models)
    }

    /// Assemble and return the final [`Catalog`].
    pub fn build(self) -> Result<Catalog, LlmError> {
        let mut catalog = match self.base {
            Some(base) => base,
            None => Catalog::embedded()?.clone(),
        };

        if self.include_builtins {
            apply_builtin_providers(&mut catalog);
        }

        // Skip duplicate builtin overlay on `nous` since `apply_builtin_providers`
        // runs above (and omit when `include_builtins` is false).
        self.registry
            .apply_overlays_excluding(&mut catalog, &["nous"]);

        for overlay in self.extra_overlays {
            overlay.apply(&mut catalog);
        }

        for (provider_id, models) in self.provider_models {
            apply_provider_models(&mut catalog, &provider_id, models);
        }

        for (provider_id, models) in self.discovered {
            Self::apply_discovered_into(self.registry, &mut catalog, &provider_id, models);
        }

        if let Some(config) = self.user_config {
            catalog.apply_config(config)?;
        }

        if let Some(overrides) = self.price_overrides {
            catalog.apply_price_overrides(overrides);
        }

        Ok(catalog)
    }
}

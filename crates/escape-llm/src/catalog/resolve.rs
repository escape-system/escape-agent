//! Reference resolution, accessors, and unknown-id candidates.

use serde_json::Value;

use crate::error::LlmError;

use super::Catalog;
use super::EMBEDDED;
use super::convert::{default_base_url, protocol_for};
use super::reference::parse_reference;
use super::resolved::ResolvedModel;
use super::types::{ModelInfo, Protocol, ProviderInfo};
use super::util::{similar, similarity};

impl Catalog {
    /// Parse and return the embedded snapshot without keeping the cache.
    ///
    /// The gzip stream is decoded into the parser so the 8 MB JSON never
    /// occupies a process-wide string.
    pub fn from_embedded_snapshot() -> Result<Self, LlmError> {
        let decoder = flate2::read::GzDecoder::new(super::EMBEDDED_SNAPSHOT_GZ);
        Self::from_reader(decoder)
    }

    /// Parse the embedded snapshot once and return it.
    pub fn embedded() -> Result<&'static Catalog, LlmError> {
        EMBEDDED.as_ref().map_err(|message| LlmError::Catalog {
            message: message.clone(),
        })
    }

    /// Return an owned clone of the cached embedded snapshot without re-parsing JSON.
    pub fn embedded_cached() -> Result<Self, LlmError> {
        Self::embedded().cloned()
    }

    /// Alias for [`Catalog::embedded`].
    pub fn from_embedded() -> Result<&'static Catalog, LlmError> {
        Self::embedded()
    }

    #[must_use]
    pub fn models(&self) -> Vec<ModelInfo> {
        self.models_iter().cloned().collect()
    }

    #[must_use]
    pub fn providers(&self) -> Vec<ProviderInfo> {
        self.providers_iter().cloned().collect()
    }

    /// Borrow-based iterator over sorted providers without cloning entries.
    pub fn providers_iter(&self) -> impl Iterator<Item = &ProviderInfo> {
        self.sorted_providers
            .iter()
            .filter_map(|&index| self.providers.get(index))
    }

    /// Borrow-based iterator over sorted models without cloning entries.
    pub fn models_iter(&self) -> impl Iterator<Item = &ModelInfo> {
        self.sorted_models
            .iter()
            .filter_map(|&index| self.models.get(index))
    }

    /// Returns the first model in canonical sorted order without cloning the catalog.
    #[must_use]
    pub fn first_model(&self) -> Option<&ModelInfo> {
        self.sorted_models
            .first()
            .and_then(|&index| self.models.get(index))
    }

    /// Borrow-based iterator over models belonging to `provider_id` in sorted order (`O(log M)`).
    pub fn provider_models<'a>(
        &'a self,
        provider_id: &'a str,
    ) -> impl Iterator<Item = &'a ModelInfo> {
        let start = self
            .sorted_models
            .partition_point(|&index| self.models[index].provider_id.as_str() < provider_id);
        self.sorted_models[start..]
            .iter()
            .filter_map(|&index| self.models.get(index))
            .take_while(move |model| model.provider_id == provider_id)
    }

    /// Total number of cataloged models without allocating a `Vec`.
    #[must_use]
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// Total number of cataloged providers without allocating a `Vec`.
    #[must_use]
    pub fn provider_count(&self) -> usize {
        self.providers.len()
    }

    #[must_use]
    pub fn provider(&self, id: &str) -> Option<&ProviderInfo> {
        self.provider_pos(id)
            .and_then(|index| self.providers.get(index))
    }

    #[must_use]
    pub fn model(&self, provider_id: &str, id: &str) -> Option<&ModelInfo> {
        self.model_pos(provider_id, id)
            .and_then(|index| self.models.get(index))
    }

    /// Resolve `provider/id[#variant]`.
    pub fn resolve(&self, reference: &str) -> Result<ResolvedModel, LlmError> {
        let parsed = parse_reference(reference)?;
        let provider = self
            .provider(&parsed.provider)
            .ok_or_else(|| LlmError::UnknownProvider {
                provider: parsed.provider.clone(),
                candidates: self.provider_candidates(&parsed.provider),
            })?
            .clone();
        let model = self
            .model(&parsed.provider, &parsed.id)
            .ok_or_else(|| LlmError::UnknownModel {
                provider: parsed.provider.clone(),
                model: parsed.id.clone(),
                candidates: self.model_candidates(&parsed.provider, &parsed.id),
            })?
            .clone();

        let variant = parsed
            .variant
            // `#default` is the explicit "no variant": upstream normalizes it to
            // an unset selection instead of failing the lookup.
            .filter(|variant_id| !variant_id.eq_ignore_ascii_case("default"))
            .map(|variant_id| {
                model
                    .variants
                    .iter()
                    .find(|variant| variant.id == variant_id)
                    .cloned()
                    .ok_or_else(|| LlmError::UnknownVariant {
                        provider: parsed.provider.clone(),
                        model: parsed.id.clone(),
                        variant: variant_id,
                        available: model
                            .variants
                            .iter()
                            .map(|variant| variant.id.as_str().to_owned())
                            .collect(),
                    })
            })
            .transpose()?;

        let package = model.package.as_deref().unwrap_or(&provider.package);
        let protocol = if model.protocol == Protocol::Unsupported {
            protocol_for(package)
        } else {
            model.protocol
        };
        let base_url = model
            .settings
            .as_ref()
            .and_then(|settings| settings.get("baseURL"))
            .and_then(Value::as_str)
            .or_else(|| {
                provider
                    .settings
                    .as_ref()
                    .and_then(|settings| settings.get("baseURL"))
                    .and_then(Value::as_str)
            })
            .map_or_else(|| default_base_url(protocol).to_string(), str::to_string);

        Ok(ResolvedModel {
            model,
            provider,
            variant,
            protocol,
            base_url,
            reference: reference.to_string(),
        })
    }

    fn provider_candidates(&self, query: &str) -> Vec<String> {
        let mut matches: Vec<&str> = self
            .providers
            .iter()
            .map(|provider| provider.id.as_str())
            .filter(|id| similar(id, query))
            .collect();
        matches.sort_unstable();
        matches.truncate(5);
        matches.into_iter().map(str::to_string).collect()
    }

    fn model_candidates(&self, provider_id: &str, query: &str) -> Vec<String> {
        let mut matches: Vec<(usize, &str)> = self
            .models
            .iter()
            .filter(|model| model.provider_id == provider_id)
            .filter_map(|model| {
                let rank = similarity(&model.id, query)?;
                Some((rank, model.id.as_str()))
            })
            .collect();
        matches.sort_unstable();
        matches.truncate(5);
        matches
            .into_iter()
            .map(|(_, id)| format!("{provider_id}/{id}"))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Catalog;

    #[test]
    fn borrowed_iterators_and_provider_slice_match_owned_vectors() {
        let catalog = Catalog::embedded().expect("embedded catalog");
        assert_eq!(catalog.model_count(), catalog.models().len());
        assert_eq!(catalog.provider_count(), catalog.providers().len());

        let owned_first = catalog.models().into_iter().next();
        assert_eq!(catalog.first_model(), owned_first.as_ref());

        let owned_providers = catalog.providers();
        let borrowed_providers: Vec<_> = catalog.providers_iter().collect();
        assert_eq!(borrowed_providers.len(), owned_providers.len());
        assert!(
            borrowed_providers
                .iter()
                .zip(owned_providers.iter())
                .all(|(a, b)| *a == b)
        );

        let Some(sample_pid) = catalog.providers_iter().next().map(|p| p.id.as_str()) else {
            return;
        };
        let expected: Vec<_> = catalog
            .models_iter()
            .filter(|m| m.provider_id == sample_pid)
            .collect();
        let sliced: Vec<_> = catalog.provider_models(sample_pid).collect();
        assert_eq!(sliced, expected);
    }
}

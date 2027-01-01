//! Bundled models.dev catalog, model resolution, and configuration overlays.
//!
//! The snapshot is embedded at build time, parsed once on first use, and never
//! performs network or file I/O. Configuration is supplied as an already-merged
//! `providers` JSON object.

mod cell;
mod convert;
mod cost;
pub mod discovery;
mod overlay;
mod reference;
pub mod refresh;
mod resolve;
mod resolved;
mod shared_str;
mod snapshot;
mod source;
#[cfg(test)]
mod tests;
mod time;
mod types;
mod util;
mod v1;
pub(crate) mod variants;

use std::fmt;
use std::sync::LazyLock;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::error::LlmError;

pub use cell::CatalogCell;
pub use cost::calculate_cost;
pub use reference::{ModelRef, parse_reference};
pub use resolved::ResolvedModel;
pub use shared_str::SharedStr;

/// Drop interned catalog strings that no live catalog still holds.
pub fn gc_interned_strings() {
    shared_str::gc();
}
pub use time::parse_release_date;
pub use types::{
    Activation, Capabilities, Compatibility, Cost, CostCache, CostTier, CostTierKind, Limit,
    ModelInfo, ModelStatus, ModelTime, PriceOverride, PriceOverrideMap, Protocol, ProviderInfo,
    Variant,
};
pub use variants::ReasoningSupport;

/// Gzip-compressed models.dev snapshot. The raw JSON is about 8 MB; keeping
/// that string resident pushes idle RSS over the process budget.
pub const EMBEDDED_SNAPSHOT_GZ: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/models-snapshot.json.gz"));

/// Decompress the bundled snapshot. Callers parse it and drop the JSON so the
/// 8 MB string does not stay resident.
pub fn embedded_snapshot_json() -> Result<String, LlmError> {
    use std::io::Read;

    let mut decoder = flate2::read::GzDecoder::new(EMBEDDED_SNAPSHOT_GZ);
    let mut json = String::new();
    decoder
        .read_to_string(&mut json)
        .map_err(|error| LlmError::Catalog {
            message: format!("decompress embedded model catalog: {error}"),
        })?;
    Ok(json)
}

static EMBEDDED: LazyLock<Result<Catalog, String>> =
    LazyLock::new(|| Catalog::from_embedded_snapshot().map_err(|error| error.to_string()));

/// Return a cloned [`Catalog`] parsed from the embedded snapshot, reusing the
/// process-wide `LazyLock` cache so callers (such as hot config reload) do not
/// re-parse the snapshot JSON.
pub fn embedded_catalog() -> Result<Catalog, LlmError> {
    Catalog::embedded_cached()
}

/// An ordered JSON object. Models.dev uses object insertion order to pick a
/// model's default API, so the catalog cannot rely on `serde_json::Map` order.
#[derive(Debug)]
pub struct Ordered<T>(pub Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Ordered<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for OrderedVisitor<T> {
            type Value = Ordered<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, value)) = map.next_entry::<String, T>()? {
                    entries.push((key, value));
                }
                Ok(Ordered(entries))
            }
        }

        deserializer.deserialize_map(OrderedVisitor(std::marker::PhantomData))
    }
}

impl<T> Default for Ordered<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

/// Catalog of providers and models with a reference index.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    providers: Vec<ProviderInfo>,
    models: Vec<ModelInfo>,
    /// Indices into `providers` sorted by `provider.id` (avoids duplicating id `String`s).
    sorted_providers: Vec<usize>,
    /// Indices into `models` sorted by `(model.provider_id, model.id)`.
    sorted_models: Vec<usize>,
}

impl Catalog {
    pub(super) fn provider_pos(&self, id: &str) -> Option<usize> {
        let pos = self
            .sorted_providers
            .binary_search_by(|&index| self.providers[index].id.as_str().cmp(id))
            .ok()?;
        Some(self.sorted_providers[pos])
    }

    pub(super) fn model_pos(&self, provider_id: &str, id: &str) -> Option<usize> {
        let pos = self
            .sorted_models
            .binary_search_by(|&index| {
                let model = &self.models[index];
                (model.provider_id.as_str(), model.id.as_str()).cmp(&(provider_id, id))
            })
            .ok()?;
        Some(self.sorted_models[pos])
    }

    pub(super) fn insert_provider_sorted(&mut self, index: usize) {
        let id = self.providers[index].id.as_str();
        if let Err(pos) = self
            .sorted_providers
            .binary_search_by(|&existing| self.providers[existing].id.as_str().cmp(id))
        {
            self.sorted_providers.insert(pos, index);
        }
    }

    pub(super) fn insert_model_sorted(&mut self, index: usize) {
        let target = &self.models[index];
        let key = (target.provider_id.as_str(), target.id.as_str());
        if let Err(pos) = self.sorted_models.binary_search_by(|&existing| {
            let item = &self.models[existing];
            (item.provider_id.as_str(), item.id.as_str()).cmp(&key)
        }) {
            self.sorted_models.insert(pos, index);
        }
    }

    /// Insert or replace a provider definition while preserving index lookups.
    pub fn upsert_provider(&mut self, provider: ProviderInfo) {
        if let Some(index) = self.provider_pos(&provider.id) {
            self.providers[index] = provider;
        } else {
            let index = self.providers.len();
            self.providers.push(provider);
            self.insert_provider_sorted(index);
        }
    }

    /// Insert or replace models for `provider_id`, keeping lookup indices synced.
    pub fn upsert_provider_models(&mut self, models: Vec<ModelInfo>) {
        for model in models {
            if let Some(index) = self.model_pos(&model.provider_id, &model.id) {
                self.models[index] = model;
            } else {
                let index = self.models.len();
                self.models.push(model);
                self.insert_model_sorted(index);
            }
        }
    }

    /// Drop every model of `provider_id` whose id is absent from `keep`.
    ///
    /// A provider that publishes its own model list is authoritative for
    /// **membership**: a model the subscription no longer includes must stop
    /// being offered, even though `models.dev` still lists it (verified live:
    /// `space-bunny` answers `isn't included in OpenCode Go`, `glm-5.2` answers
    /// `has been deprecated`). Callers gate this on
    /// [`refresh::is_plausible_provider_list`] so a truncated response never
    /// empties the provider. Returns the number of models removed.
    pub fn retain_provider_models(
        &mut self,
        provider_id: &str,
        keep: &std::collections::HashSet<String>,
    ) -> usize {
        let before = self.models.len();
        self.models
            .retain(|model| model.provider_id != provider_id || keep.contains(model.id.as_str()));
        let removed = before - self.models.len();
        if removed > 0 {
            self.reindex();
        }
        removed
    }
}

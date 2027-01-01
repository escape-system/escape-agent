//! Snapshot parsing and provider/model aggregation into a catalog.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Read;
use std::sync::{Arc, LazyLock};

use serde::Deserializer;
use serde::de::{MapAccess, Visitor};
use serde_json::{Map, Value};

use crate::error::LlmError;

use super::Catalog;
use super::convert::{cost_from_source, model_info};
use super::shared_str::SharedStr;
use super::source::{Route, SourceModel, SourceProvider, select_route};
use super::types::{
    Activation, Capabilities, Cost, CostTierKind, ModelInfo, ProviderInfo, Variant,
};
use super::util::most_common;
use super::v1::convert_provider_v1;
use super::variants::{ReasoningSupport, variants_for};

static EMPTY_VARIANTS: LazyLock<Arc<Vec<Variant>>> = LazyLock::new(|| Arc::new(Vec::new()));
static EMPTY_COST: LazyLock<Arc<Vec<Cost>>> = LazyLock::new(|| Arc::new(Vec::new()));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CostKey {
    tier_kind: Option<u8>,
    tier_size: Option<u64>,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
}

impl CostKey {
    fn from_cost(cost: &Cost) -> Self {
        let (tier_kind, tier_size) = cost.tier.map_or((None, None), |tier| {
            let kind = match tier.kind {
                CostTierKind::Context => 0,
            };
            (Some(kind), Some(tier.size))
        });
        Self {
            tier_kind,
            tier_size,
            input: canonical_f64_bits(cost.input),
            output: canonical_f64_bits(cost.output),
            cache_read: canonical_f64_bits(cost.cache.read),
            cache_write: canonical_f64_bits(cost.cache.write),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CostSliceKey {
    Single(CostKey),
    Many(Vec<CostKey>),
}

impl CostSliceKey {
    fn from_slice(costs: &[Cost]) -> Self {
        if let [single] = costs {
            Self::Single(CostKey::from_cost(single))
        } else {
            Self::Many(costs.iter().map(CostKey::from_cost).collect())
        }
    }
}

fn canonical_f64_bits(value: f64) -> u64 {
    if value.is_nan() {
        f64::NAN.to_bits()
    } else {
        let bits = value.to_bits();
        if bits == (-0.0_f64).to_bits() {
            0
        } else {
            bits
        }
    }
}

/// Parse-local deduplication tables dropped as soon as snapshot loading finishes.
#[derive(Debug, Default)]
pub(super) struct SnapshotIntern {
    strings: HashSet<SharedStr>,
    settings: HashMap<String, Arc<Map<String, Value>>>,
    capabilities: HashMap<Capabilities, Arc<Capabilities>>,
    variants: HashMap<String, Arc<Vec<Variant>>>,
    costs: HashMap<CostSliceKey, Arc<Vec<Cost>>>,
}

impl SnapshotIntern {
    pub(super) fn intern_local_str(&mut self, value: &str) -> SharedStr {
        if let Some(existing) = self.strings.get(value) {
            return existing.clone();
        }
        let owned = SharedStr::uninterned(value);
        self.strings.insert(owned.clone());
        owned
    }

    pub(super) fn intern_settings(&mut self, slot: &mut Option<Arc<Map<String, Value>>>) {
        let Some(current) = slot.as_ref() else {
            return;
        };
        if let Ok(key) = serde_json::to_string(current.as_ref()) {
            if let Some(shared) = self.settings.get(&key) {
                *slot = Some(Arc::clone(shared));
            } else {
                self.settings.insert(key, Arc::clone(current));
            }
        }
    }

    pub(super) fn intern_capabilities(&mut self, value: Capabilities) -> Arc<Capabilities> {
        if let Some(existing) = self.capabilities.get(&value) {
            return Arc::clone(existing);
        }
        let shared = Arc::new(value.clone());
        self.capabilities.insert(value, Arc::clone(&shared));
        shared
    }

    pub(super) fn empty_variants() -> Arc<Vec<Variant>> {
        Arc::clone(LazyLock::force(&EMPTY_VARIANTS))
    }

    pub(super) fn intern_variants(&mut self, mut value: Vec<Variant>) -> Arc<Vec<Variant>> {
        if value.is_empty() {
            return Arc::clone(LazyLock::force(&EMPTY_VARIANTS));
        }
        if let Ok(key) = serde_json::to_string(&value) {
            if let Some(existing) = self.variants.get(&key) {
                return Arc::clone(existing);
            }
            value.shrink_to_fit();
            let shared = Arc::new(value);
            self.variants.insert(key, Arc::clone(&shared));
            return shared;
        }
        value.shrink_to_fit();
        Arc::new(value)
    }

    pub(super) fn intern_cost(&mut self, mut value: Vec<Cost>) -> Arc<Vec<Cost>> {
        if value.is_empty() {
            return Arc::clone(LazyLock::force(&EMPTY_COST));
        }
        let key = CostSliceKey::from_slice(&value);
        if let Some(existing) = self.costs.get(&key) {
            return Arc::clone(existing);
        }
        value.shrink_to_fit();
        let shared = Arc::new(value);
        self.costs.insert(key, Arc::clone(&shared));
        shared
    }
}

fn shrink_provider(provider: &mut ProviderInfo) {
    provider.id.shrink_to_fit();
    if let Some(canonical) = &mut provider.canonical {
        canonical.shrink_to_fit();
    }
    provider.name.shrink_to_fit();
    provider.package.shrink_to_fit();
    provider.env.shrink_to_fit();
}

pub(super) fn assemble_provider_models(
    provider_id: &str,
    provider_name: String,
    env: Vec<String>,
    source_models: Vec<(String, SourceModel)>,
    intern: &mut SnapshotIntern,
) -> Option<(ProviderInfo, Vec<ModelInfo>)> {
    let mut routes: Vec<(SourceModel, Route)> = Vec::new();
    for (model_key, model) in source_models {
        let model_id = if model.id.is_empty() {
            model_key
        } else {
            model.id.clone()
        };
        let mut model = model;
        if model.id.is_empty() {
            model.id = model_id;
        }
        if !matches!(model.kind.as_str(), "chat" | "decision" | "image") {
            continue;
        }
        if let Some(route) = select_route(&model) {
            routes.push((model, route));
        }
    }
    if routes.is_empty() {
        return None;
    }

    // Deterministic order before frequency voting (`most_common`) and emission.
    routes.sort_by(|(a, _), (b, _)| a.id.cmp(&b.id));

    let route_packages: Vec<String> = routes
        .iter()
        .map(|(_, route)| route.package.clone())
        .collect();
    let package = most_common(&route_packages).unwrap_or_default();
    let base_url = common_base_url(&routes);

    let mut provider = ProviderInfo {
        id: provider_id.to_owned(),
        canonical: None,
        name: provider_name,
        activation: Activation::Auto,
        package: package.clone(),
        compatibility: None,
        settings: base_url.as_ref().map(|url| {
            let mut map = Map::new();
            map.insert("baseURL".to_string(), Value::String(url.clone()));
            Arc::new(map)
        }),
        headers: None,
        body: None,
        env,
    };
    shrink_provider(&mut provider);
    intern.intern_settings(&mut provider.settings);

    let mut models = Vec::with_capacity(routes.len());
    for (source_model, route) in routes {
        let base_cost = source_model
            .cost
            .as_ref()
            .map(cost_from_source)
            .unwrap_or_default();
        let mut info = model_info(
            provider_id,
            &package,
            base_url.as_deref(),
            &source_model,
            &route,
            base_cost,
            intern,
        );
        let mut variants = variants_for(
            &info,
            &route.package,
            route.protocol,
            &ReasoningSupport::from_source(&source_model.capabilities.reasoning),
        );
        for variant in &mut variants {
            intern.intern_settings(&mut variant.settings);
        }
        intern.intern_settings(&mut info.settings);
        info.variants = intern.intern_variants(variants);
        models.push(info);
    }
    Some((provider, models))
}

fn common_base_url(routes: &[(SourceModel, Route)]) -> Option<String> {
    let urls: Vec<&str> = routes
        .iter()
        .map(|(_, route)| route.base_url.as_deref())
        .collect::<Option<Vec<&str>>>()?;
    most_common(&urls).map(str::to_string)
}

fn parse_streaming(json: &str) -> Result<Catalog, LlmError> {
    parse_deserializer(serde_json::Deserializer::from_str(json))
}

fn parse_reader(reader: impl Read) -> Result<Catalog, LlmError> {
    parse_deserializer(serde_json::Deserializer::from_reader(reader))
}

fn parse_deserializer<'de, R>(
    mut deserializer: serde_json::Deserializer<R>,
) -> Result<Catalog, LlmError>
where
    R: serde_json::de::Read<'de>,
{
    struct StreamingCatalogVisitor;

    impl<'de> Visitor<'de> for StreamingCatalogVisitor {
        type Value = Catalog;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a models.dev catalog JSON object")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut intern = SnapshotIntern::default();
            let mut catalog = Catalog {
                providers: Vec::with_capacity(map.size_hint().unwrap_or(0)),
                models: Vec::new(),
                sorted_providers: Vec::new(),
                sorted_models: Vec::new(),
            };

            while let Some((key, source)) = map.next_entry::<String, SourceProvider>()? {
                let (key, source) = if source.npm.is_some() {
                    convert_provider_v1(key, source)
                } else {
                    (key, source)
                };
                let provider_id = if source.id.is_empty() { key } else { source.id };
                if let Some((provider, models)) = assemble_provider_models(
                    &provider_id,
                    source.name,
                    source.env,
                    source.models.0,
                    &mut intern,
                ) {
                    catalog.models.extend(models);
                    catalog.providers.push(provider);
                }
            }
            drop(intern);
            Ok(catalog)
        }
    }

    match deserializer.deserialize_map(StreamingCatalogVisitor) {
        Ok(catalog) => {
            deserializer.end().map_err(|error| LlmError::Catalog {
                message: error.to_string(),
            })?;
            Ok(catalog)
        }
        Err(error) => Err(LlmError::Catalog {
            message: error.to_string(),
        }),
    }
}

fn finish_catalog(mut catalog: Catalog) -> Catalog {
    catalog.reindex();
    catalog.shrink_vectors();
    super::shared_str::gc();
    catalog
}

impl Catalog {
    /// Parse a models.dev snapshot (v1 or v2).
    pub fn from_snapshot(json: &str) -> Result<Self, LlmError> {
        parse_streaming(json).map(finish_catalog)
    }

    /// Parse an owned models.dev JSON string and release the raw buffer
    /// immediately before indexing/compacting, reducing peak memory.
    pub fn from_owned_snapshot(json: String) -> Result<Self, LlmError> {
        let catalog = parse_streaming(&json)?;
        drop(json);
        Ok(finish_catalog(catalog))
    }

    /// Parse a models.dev snapshot from a reader without retaining the raw JSON.
    pub fn from_reader(reader: impl Read) -> Result<Self, LlmError> {
        parse_reader(reader).map(finish_catalog)
    }

    /// Release excess capacity in internal vectors after bulk assembly.
    pub fn shrink_to_fit(&mut self) {
        self.shrink_vectors();
        let mut intern = SnapshotIntern::default();
        for provider in &mut self.providers {
            intern.intern_settings(&mut provider.settings);
        }
        for model in &mut self.models {
            intern.intern_settings(&mut model.settings);
            if Arc::strong_count(&model.variants) == 1 {
                for variant in Arc::make_mut(&mut model.variants) {
                    intern.intern_settings(&mut variant.settings);
                }
            }
        }
        self.intern_shared_payloads(&mut intern);
        drop(intern);
        super::shared_str::gc();
    }

    fn shrink_vectors(&mut self) {
        self.providers.shrink_to_fit();
        self.models.shrink_to_fit();
        self.sorted_providers.shrink_to_fit();
        self.sorted_models.shrink_to_fit();
        for provider in &mut self.providers {
            shrink_provider(provider);
        }
        for model in &mut self.models {
            if Arc::strong_count(&model.variants) == 1 {
                Arc::make_mut(&mut model.variants).shrink_to_fit();
            }
            if Arc::strong_count(&model.cost) == 1 {
                Arc::make_mut(&mut model.cost).shrink_to_fit();
            }
            if Arc::strong_count(&model.capabilities) == 1 {
                let capabilities = Arc::make_mut(&mut model.capabilities);
                capabilities.input.shrink_to_fit();
                capabilities.output.shrink_to_fit();
            }
        }
    }

    /// Share identical capability, variant, and cost payloads across models.
    fn intern_shared_payloads(&mut self, intern: &mut SnapshotIntern) {
        let mut capabilities: HashSet<Arc<Capabilities>> = HashSet::new();
        for model in &mut self.models {
            if let Some(existing) = capabilities.get(&model.capabilities) {
                model.capabilities = Arc::clone(existing);
            } else {
                capabilities.insert(Arc::clone(&model.capabilities));
            }
            if model.variants.is_empty() {
                let empty = LazyLock::force(&EMPTY_VARIANTS);
                if !Arc::ptr_eq(&model.variants, empty) {
                    model.variants = Arc::clone(empty);
                }
            } else if let Ok(key) = serde_json::to_string(model.variants.as_ref()) {
                if let Some(existing) = intern.variants.get(&key) {
                    model.variants = Arc::clone(existing);
                } else {
                    intern.variants.insert(key, Arc::clone(&model.variants));
                }
            }
            if model.cost.is_empty() {
                let empty = LazyLock::force(&EMPTY_COST);
                if !Arc::ptr_eq(&model.cost, empty) {
                    model.cost = Arc::clone(empty);
                }
            } else {
                let key = CostSliceKey::from_slice(model.cost.as_ref());
                if let Some(existing) = intern.costs.get(&key) {
                    model.cost = Arc::clone(existing);
                } else {
                    intern.costs.insert(key, Arc::clone(&model.cost));
                }
            }
        }
        drop(capabilities);
    }
}

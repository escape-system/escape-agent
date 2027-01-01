//! Snapshot parsing and provider/model aggregation into a catalog.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::sync::Arc;

use serde::Deserializer;
use serde::de::{MapAccess, Visitor};
use serde_json::{Map, Value};

use crate::error::LlmError;

use super::Catalog;
use super::convert::{cost_from_source, model_info};
use super::source::{Route, SourceModel, SourceProvider, select_route};
use super::types::{Activation, ModelInfo, ProviderInfo};
use super::util::most_common;
use super::v1::convert_provider_v1;
use super::variants::{ReasoningSupport, variants_for};

pub(super) fn assemble_provider_models(
    provider_id: &str,
    provider_name: String,
    env: Vec<String>,
    source_models: Vec<(String, SourceModel)>,
    intern: &mut HashMap<String, Arc<Map<String, Value>>>,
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
    intern_settings(intern, &mut provider.settings);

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
        );
        let mut variants = variants_for(
            &info,
            &route.package,
            route.protocol,
            &ReasoningSupport::from_source(&source_model.capabilities.reasoning),
        );
        for variant in &mut variants {
            intern_settings(intern, &mut variant.settings);
        }
        intern_settings(intern, &mut info.settings);
        info.variants = Arc::new(variants);
        models.push(info);
    }
    Some((provider, models))
}

fn intern_settings(
    intern: &mut HashMap<String, Arc<Map<String, Value>>>,
    slot: &mut Option<Arc<Map<String, Value>>>,
) {
    let Some(current) = slot.as_ref() else {
        return;
    };
    if let Ok(key) = serde_json::to_string(current.as_ref()) {
        if let Some(shared) = intern.get(&key) {
            *slot = Some(Arc::clone(shared));
        } else {
            intern.insert(key, Arc::clone(current));
        }
    }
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
            let mut intern: HashMap<String, Arc<Map<String, Value>>> = HashMap::new();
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
    catalog.shrink_to_fit();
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
        self.providers.shrink_to_fit();
        self.models.shrink_to_fit();
        self.sorted_providers.shrink_to_fit();
        self.sorted_models.shrink_to_fit();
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
        let mut intern: HashMap<String, Arc<Map<String, Value>>> = HashMap::new();
        for model in &mut self.models {
            intern_settings(&mut intern, &mut model.settings);
            if Arc::strong_count(&model.variants) == 1 {
                for variant in Arc::make_mut(&mut model.variants) {
                    intern_settings(&mut intern, &mut variant.settings);
                }
            }
        }
        drop(intern);
        self.intern_shared_payloads();
        super::shared_str::gc();
    }

    /// Share identical capability and variant payloads across models.
    fn intern_shared_payloads(&mut self) {
        let mut capabilities: Vec<Arc<super::types::Capabilities>> = Vec::new();
        let mut variants: Vec<Arc<Vec<super::types::Variant>>> = Vec::new();
        let mut costs: Vec<Arc<Vec<super::types::Cost>>> = Vec::new();
        for model in &mut self.models {
            if let Some(existing) = capabilities
                .iter()
                .find(|candidate| candidate.as_ref() == model.capabilities.as_ref())
            {
                model.capabilities = Arc::clone(existing);
            } else {
                capabilities.push(Arc::clone(&model.capabilities));
            }
            if let Some(existing) = variants
                .iter()
                .find(|candidate| candidate.as_ref() == model.variants.as_ref())
            {
                model.variants = Arc::clone(existing);
            } else {
                variants.push(Arc::clone(&model.variants));
            }
            if let Some(existing) = costs
                .iter()
                .find(|candidate| candidate.as_ref() == model.cost.as_ref())
            {
                model.cost = Arc::clone(existing);
            } else {
                costs.push(Arc::clone(&model.cost));
            }
        }
    }
}

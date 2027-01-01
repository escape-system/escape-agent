//! Declarative catalog of built-in LLM provider plugins.

mod primary;
mod secondary;

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::catalog::discovery::DiscoveryApi;
use crate::catalog::refresh::{NOUS_PROVIDER_ID, apply_builtin_providers};
use crate::catalog::variants::{ReasoningSupport, variants_for};
use crate::catalog::{
    Activation, Capabilities, Catalog, Compatibility, Cost, CostCache, Limit, ModelInfo,
    ModelStatus, ModelTime, Protocol, ProviderInfo, parse_release_date,
};
use crate::provider_quota_capability;

use super::traits::{
    DescriptorPlugin, DiscoveryAuthKind, DiscoveryEndpointSpec, IntegrationAuthSpec,
    ProviderDescriptor, ProviderPlugin, ProviderRateDefaults,
};

pub(super) const MALIBU_PROVIDER_ID: &str = "malibu";
pub(super) const MALIBU_BASE_URL: &str = "https://api.malibu.tech/v1";
const MALIBU_STARTER_MODEL_ID: &str = "deepseek-v4.1-flash-1214";
const MALIBU_PACKAGE: &str = "@ai-sdk/openai-compatible";

pub(super) const OPENDESIGN_PROVIDER_ID: &str = "opendesign";
pub(super) const OPENDESIGN_BASE_URL: &str = "https://amr-link.open-design.ai/v1";
const OPENDESIGN_PACKAGE: &str = "@ai-sdk/openai-compatible";
const OPENDESIGN_STARTER_MODELS: [(&str, &str); 3] = [
    ("deepseek-v4.1-flash-1214", "DeepSeek V4.1 Flash 1214"),
    ("deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
    ("k3.2-flash", "Kimi K3.2 Flash"),
];

pub(super) struct BuiltinEntry {
    pub(super) id: &'static str,
    pub(super) display_name: &'static str,
    pub(super) aliases: &'static [&'static str],
    pub(super) package: Option<&'static str>,
    pub(super) base_url: Option<&'static str>,
    pub(super) env_vars: &'static [&'static str],
    pub(super) partners: &'static [&'static str],
    pub(super) discovery: Option<DiscoveryDef>,
    pub(super) rate_defaults: Option<ProviderRateDefaults>,
    pub(super) oauth: bool,
    pub(super) builtin_owner: bool,
    pub(super) tos_safe: bool,
    pub(super) control_plane_route: Option<&'static str>,
}

pub(super) struct DiscoveryDef {
    pub(super) api: DiscoveryApi,
    pub(super) base_url: &'static str,
    pub(super) package: Option<&'static str>,
    pub(super) auth: DiscoveryAuthKindDef,
    pub(super) headers: &'static [(&'static str, &'static str)],
}

pub(super) enum DiscoveryAuthKindDef {
    Bearer,
    Header(&'static str),
    Query(&'static str),
}

const DEFAULT_MIN_REFRESH_MS: u64 = 300_000;

fn build_descriptor(entry: &BuiltinEntry) -> ProviderDescriptor {
    let (cap, note) = if entry.id == "antigravity-acp" || entry.id == "antigravity" {
        (
            crate::quota::QuotaCapability::LiveApi,
            Some("Antigravity managed quota"),
        )
    } else {
        provider_quota_capability(entry.id)
    };

    let mut desc = ProviderDescriptor::new(entry.id, entry.display_name)
        .with_aliases(entry.aliases.iter().copied())
        .with_env(entry.env_vars.iter().copied())
        .with_subscription_partners(entry.partners.iter().copied())
        .with_quota(cap, note)
        .with_builtin_catalog_owner(entry.builtin_owner)
        .with_control_plane(entry.tos_safe, entry.control_plane_route);

    if let Some(pkg) = entry.package {
        desc = desc.with_route(pkg, entry.base_url);
    }
    if let Some(rate) = entry.rate_defaults {
        desc = desc.with_rate_defaults(rate);
    }
    if let Some(d) = &entry.discovery {
        let auth = match d.auth {
            DiscoveryAuthKindDef::Bearer => DiscoveryAuthKind::Bearer,
            DiscoveryAuthKindDef::Header(h) => DiscoveryAuthKind::header(h),
            DiscoveryAuthKindDef::Query(q) => DiscoveryAuthKind::query(q),
        };
        desc = desc.with_discovery(DiscoveryEndpointSpec {
            api: d.api,
            base_url: d.base_url.to_owned(),
            package: d.package.map(str::to_owned),
            auth,
            extra_headers: d
                .headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            min_refresh_interval_ms: DEFAULT_MIN_REFRESH_MS,
        });
    }

    let mut methods = Vec::new();
    if entry.oauth {
        methods.push(IntegrationAuthSpec::oauth("OAuth"));
    }
    methods.push(IntegrationAuthSpec::key("API Key"));
    for env_var in entry.env_vars {
        methods.push(IntegrationAuthSpec::env(*env_var, *env_var));
    }
    desc = desc.with_integration_methods(methods);

    if !entry.tos_safe || entry.control_plane_route.is_some() {
        desc = desc.with_metadata("tosSafe", json!(entry.tos_safe));
    }
    if let Some(route) = entry.control_plane_route {
        desc = desc.with_metadata("controlPlaneRoute", json!(route));
    }

    desc
}

fn apply_malibu_builtin(catalog: &mut Catalog) {
    if catalog.provider(MALIBU_PROVIDER_ID).is_none() {
        let mut settings = Map::new();
        settings.insert(
            "baseURL".to_owned(),
            Value::String(MALIBU_BASE_URL.to_owned()),
        );
        catalog.upsert_provider(ProviderInfo {
            id: MALIBU_PROVIDER_ID.to_owned(),
            canonical: Some(MALIBU_PROVIDER_ID.to_owned()),
            name: "Malibu".to_owned(),
            activation: Activation::Auto,
            package: MALIBU_PACKAGE.to_owned(),
            compatibility: None,
            settings: Some(Arc::new(settings)),
            headers: None,
            body: None,
            env: vec!["MALIBU_API_KEY".to_owned()],
        });
    }
    if catalog
        .model(MALIBU_PROVIDER_ID, MALIBU_STARTER_MODEL_ID)
        .is_none()
    {
        let mut settings = Map::new();
        settings.insert(
            "baseURL".to_owned(),
            Value::String(MALIBU_BASE_URL.to_owned()),
        );
        let mut model = ModelInfo::default_for(MALIBU_PROVIDER_ID, MALIBU_STARTER_MODEL_ID);
        model.name = crate::catalog::SharedStr::intern("DeepSeek V4.1 Flash 1214");
        model.family = Some(crate::catalog::SharedStr::intern("deepseek"));
        model.kind = Some(crate::catalog::SharedStr::intern("chat"));
        model.package = Some(crate::catalog::SharedStr::intern(MALIBU_PACKAGE));
        model.protocol = Protocol::OpenAiChat;
        model.settings = Some(Arc::new(settings));
        model.limit = Limit {
            context: 1_048_576,
            input: None,
            output: 131_072,
        };
        model.capabilities = Arc::new(Capabilities {
            tools: true,
            input: vec![
                crate::catalog::SharedStr::intern("text"),
                crate::catalog::SharedStr::intern("image"),
            ],
            output: vec![crate::catalog::SharedStr::intern("text")],
            temperature: Some(true),
        });
        model.compatibility = Some(Box::new(Compatibility {
            reasoning_field: Some("reasoning_content".to_owned()),
            max_tokens_field: None,
            media_input: None,
        }));
        model.cost = Arc::new(vec![Cost::default()]);
        model.status = ModelStatus::Active;
        model.enabled = true;
        model.time = ModelTime {
            released: parse_release_date("2026-12-14"),
        };
        let support = ReasoningSupport {
            supported: true,
            toggle: false,
            effort: Some(vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
            ]),
            budget: None,
        };
        model.variants = Arc::new(variants_for(
            &model,
            MALIBU_PACKAGE,
            Protocol::OpenAiChat,
            &support,
        ));
        catalog.upsert_provider_models(vec![model]);
    }
}

fn opendesign_starter_model(model_id: &str, display_name: &str) -> ModelInfo {
    let mut settings = Map::new();
    settings.insert(
        "baseURL".to_owned(),
        Value::String(OPENDESIGN_BASE_URL.to_owned()),
    );
    let mut model = ModelInfo::default_for(OPENDESIGN_PROVIDER_ID, model_id);
    model.name = crate::catalog::SharedStr::intern(display_name);
    model.kind = Some(crate::catalog::SharedStr::intern("chat"));
    model.package = Some(crate::catalog::SharedStr::intern(OPENDESIGN_PACKAGE));
    model.protocol = Protocol::OpenAiChat;
    model.settings = Some(Arc::new(settings));
    model.compatibility = Some(Box::new(Compatibility {
        reasoning_field: Some("reasoning_content".to_owned()),
        max_tokens_field: None,
        media_input: None,
    }));
    model.status = ModelStatus::Active;
    model.enabled = true;

    let support = if model_id == "k3.2-flash" {
        model.family = Some(crate::catalog::SharedStr::intern("kimi"));
        model.limit = Limit {
            context: 1_048_576,
            input: None,
            output: 65_536,
        };
        model.capabilities = Arc::new(Capabilities {
            tools: true,
            input: vec![
                crate::catalog::SharedStr::intern("text"),
                crate::catalog::SharedStr::intern("image"),
                crate::catalog::SharedStr::intern("video"),
            ],
            output: vec![crate::catalog::SharedStr::intern("text")],
            temperature: Some(true),
        });
        model.cost = Arc::new(vec![Cost {
            tier: None,
            input: 0.30,
            output: 1.20,
            cache: CostCache {
                read: 0.006,
                write: 0.0,
            },
        }]);
        model.time = ModelTime {
            released: parse_release_date("2026-12-20"),
        };
        ReasoningSupport {
            supported: true,
            toggle: false,
            effort: Some(vec!["low".to_owned(), "high".to_owned(), "max".to_owned()]),
            budget: None,
        }
    } else {
        model.family = Some(crate::catalog::SharedStr::intern("deepseek"));
        model.limit = Limit {
            context: 1_050_000,
            input: None,
            output: 65_536,
        };
        model.capabilities = Arc::new(Capabilities {
            tools: true,
            input: vec![
                crate::catalog::SharedStr::intern("text"),
                crate::catalog::SharedStr::intern("image"),
            ],
            output: vec![crate::catalog::SharedStr::intern("text")],
            temperature: Some(true),
        });
        model.cost = Arc::new(vec![Cost::default()]);
        model.time = ModelTime {
            released: parse_release_date("2026-12-14"),
        };
        ReasoningSupport {
            supported: true,
            toggle: false,
            effort: Some(vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
                "max".to_owned(),
            ]),
            budget: None,
        }
    };
    model.variants = Arc::new(variants_for(
        &model,
        OPENDESIGN_PACKAGE,
        Protocol::OpenAiChat,
        &support,
    ));
    model
}

fn apply_opendesign_builtin(catalog: &mut Catalog) {
    if catalog.provider(OPENDESIGN_PROVIDER_ID).is_none() {
        let mut settings = Map::new();
        settings.insert(
            "baseURL".to_owned(),
            Value::String(OPENDESIGN_BASE_URL.to_owned()),
        );
        catalog.upsert_provider(ProviderInfo {
            id: OPENDESIGN_PROVIDER_ID.to_owned(),
            canonical: Some(OPENDESIGN_PROVIDER_ID.to_owned()),
            name: "OpenDesign".to_owned(),
            activation: Activation::Auto,
            package: OPENDESIGN_PACKAGE.to_owned(),
            compatibility: None,
            settings: Some(Arc::new(settings)),
            headers: None,
            body: None,
            env: vec!["OPENDESIGN_API_KEY".to_owned()],
        });
    }
    let mut additions = Vec::new();
    for (model_id, display_name) in OPENDESIGN_STARTER_MODELS {
        if catalog.model(OPENDESIGN_PROVIDER_ID, model_id).is_some() {
            continue;
        }
        additions.push(opendesign_starter_model(model_id, display_name));
    }
    if !additions.is_empty() {
        catalog.upsert_provider_models(additions);
    }
}

fn apply_fireworks_builtin(catalog: &mut Catalog) {
    use crate::fireworks::{
        FIREWORKS_AUTO_MODEL_ID, FIREWORKS_INFERENCE_BASE, FIREWORKS_PROVIDER_ID,
    };
    const FIREWORKS_PACKAGE: &str = "@ai-sdk/fireworks";
    if catalog.provider(FIREWORKS_PROVIDER_ID).is_none() {
        let mut settings = Map::new();
        settings.insert(
            "baseURL".to_owned(),
            Value::String(FIREWORKS_INFERENCE_BASE.to_owned()),
        );
        catalog.upsert_provider(ProviderInfo {
            id: FIREWORKS_PROVIDER_ID.to_owned(),
            canonical: Some(FIREWORKS_PROVIDER_ID.to_owned()),
            name: "Fireworks AI".to_owned(),
            activation: Activation::Auto,
            package: FIREWORKS_PACKAGE.to_owned(),
            compatibility: None,
            settings: Some(Arc::new(settings)),
            headers: None,
            body: None,
            env: vec!["FIREWORKS_API_KEY".to_owned()],
        });
    }
    if catalog
        .model(FIREWORKS_PROVIDER_ID, FIREWORKS_AUTO_MODEL_ID)
        .is_none()
    {
        let mut settings = Map::new();
        settings.insert(
            "baseURL".to_owned(),
            Value::String(FIREWORKS_INFERENCE_BASE.to_owned()),
        );
        let mut model = ModelInfo::default_for(FIREWORKS_PROVIDER_ID, FIREWORKS_AUTO_MODEL_ID);
        model.name = crate::catalog::SharedStr::intern("Nexus Auto");
        model.family = Some(crate::catalog::SharedStr::intern("fireworks-router"));
        model.kind = Some(crate::catalog::SharedStr::intern("chat"));
        model.package = Some(crate::catalog::SharedStr::intern(FIREWORKS_PACKAGE));
        model.protocol = Protocol::OpenAiChat;
        model.settings = Some(Arc::new(settings));
        model.limit = Limit {
            context: 1_048_576,
            input: None,
            output: 131_072,
        };
        model.capabilities = Arc::new(Capabilities {
            tools: true,
            input: vec![
                crate::catalog::SharedStr::intern("text"),
                crate::catalog::SharedStr::intern("image"),
            ],
            output: vec![crate::catalog::SharedStr::intern("text")],
            temperature: Some(true),
        });
        model.cost = Arc::new(vec![Cost::default()]);
        model.status = ModelStatus::Active;
        model.enabled = true;
        let support = ReasoningSupport {
            supported: true,
            toggle: false,
            effort: Some(vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
                "xhigh".to_owned(),
            ]),
            budget: None,
        };
        model.variants = Arc::new(variants_for(
            &model,
            FIREWORKS_PACKAGE,
            Protocol::OpenAiChat,
            &support,
        ));
        catalog.upsert_provider_models(vec![model]);
    }
}

/// Construct the default list of built-in [`ProviderPlugin`] registrations.
#[must_use]
pub fn builtin_plugins() -> Vec<Arc<dyn ProviderPlugin>> {
    primary::ENTRIES
        .iter()
        .chain(secondary::ENTRIES.iter())
        .map(|entry| -> Arc<dyn ProviderPlugin> {
            let desc = build_descriptor(entry);
            let mut plugin = DescriptorPlugin::new(desc);
            if entry.id == NOUS_PROVIDER_ID {
                plugin = plugin.with_overlay(Arc::new(super::traits::FnCatalogOverlay::new(
                    "builtin-frontier-and-nous",
                    apply_builtin_providers,
                )));
            } else if entry.id == MALIBU_PROVIDER_ID {
                plugin = plugin.with_overlay(Arc::new(super::traits::FnCatalogOverlay::new(
                    "builtin-malibu",
                    apply_malibu_builtin,
                )));
            } else if entry.id == OPENDESIGN_PROVIDER_ID {
                plugin = plugin.with_overlay(Arc::new(super::traits::FnCatalogOverlay::new(
                    "builtin-opendesign",
                    apply_opendesign_builtin,
                )));
            } else if entry.id == crate::fireworks::FIREWORKS_PROVIDER_ID {
                plugin = plugin.with_overlay(Arc::new(super::traits::FnCatalogOverlay::new(
                    "builtin-fireworks-nexus",
                    apply_fireworks_builtin,
                )));
            }
            Arc::new(plugin)
        })
        .collect()
}

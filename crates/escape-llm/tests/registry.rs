//! Integration tests for modular provider registry, dialect synthesis, and catalog pipeline.

use std::sync::Arc;

use escape_llm::registry::{
    CatalogOverlay, CatalogPipeline, DescriptorPlugin, ProviderDescriptor, ProviderRegistry,
    ReasoningDialect, ReasoningSupport,
};
use escape_llm::{Catalog, ModelInfo, Protocol, QuotaCapability, Variant};
use serde_json::{Map, Value, json};

#[test]
fn builtin_registry_exposes_providers_aliases_partners_and_tos_flags() {
    let reg = ProviderRegistry::builtin();
    assert!(reg.list().len() >= 30);

    assert_eq!(reg.canonical_id("zen"), "opencode");
    assert_eq!(reg.canonical_id("go"), "opencode-go");
    assert_eq!(reg.canonical_id("gemini"), "google");
    assert_eq!(reg.canonical_id("vertex"), "google-vertex");

    assert_eq!(reg.subscription_partners("opencode"), vec!["opencode-go"]);
    assert_eq!(reg.subscription_partners("opencode-go"), vec!["opencode"]);

    let acp = reg.descriptor("antigravity-acp").expect("antigravity-acp");
    assert!(acp.tos_safe);
    assert_eq!(
        acp.control_plane_route.as_deref(),
        Some("/api/antigravity/acp")
    );
    assert_eq!(acp.quota.0, QuotaCapability::LiveApi);

    let legacy = reg.descriptor("antigravity").expect("antigravity");
    assert!(!legacy.tos_safe);
    assert_eq!(reg.quota_capability("deepseek").0, QuotaCapability::LiveApi);
    assert_eq!(
        reg.quota_capability("opencode").0,
        QuotaCapability::RateLimitHeadersOnly
    );
}

struct CustomDialect;

impl ReasoningDialect for CustomDialect {
    fn id(&self) -> &'static str {
        "custom-acme"
    }

    fn synthesize_variants(
        &self,
        _model: &ModelInfo,
        _package: &str,
        _protocol: Protocol,
        support: &ReasoningSupport,
    ) -> Vec<Variant> {
        if !support.supported {
            return Vec::new();
        }
        vec![Variant {
            id: "turbo".to_owned(),
            settings: Some(Arc::new(Map::from_iter([(
                "reasoningEffort".to_owned(),
                Value::String("turbo".to_owned()),
            )]))),
            headers: None,
            body: None,
        }]
    }
}

struct AcmeOverlay;

impl CatalogOverlay for AcmeOverlay {
    fn id(&self) -> &'static str {
        "acme-models"
    }

    fn apply(&self, catalog: &mut Catalog) {
        let mut m = ModelInfo::default_for("acme", "acme-reasoner");
        m.protocol = Protocol::OpenAiChat;
        m.package = Some("@acme/ai".to_owned());
        m.variants = vec![Variant {
            id: "turbo".to_owned(),
            settings: None,
            headers: None,
            body: None,
        }];
        catalog.upsert_provider(escape_llm::ProviderInfo {
            id: "acme".to_owned(),
            canonical: None,
            name: "Acme AI".to_owned(),
            activation: escape_llm::Activation::Auto,
            package: "@acme/ai".to_owned(),
            compatibility: None,
            settings: None,
            headers: None,
            body: None,
            env: vec!["ACME_API_KEY".to_owned()],
        });
        catalog.upsert_provider_models(vec![m]);
    }
}

#[test]
fn custom_plugin_dialect_and_catalog_pipeline_assemble_cleanly() {
    let mut reg = ProviderRegistry::builtin();
    let plugin = DescriptorPlugin::new(
        ProviderDescriptor::new("acme", "Acme AI")
            .with_route("@acme/ai", Some("https://acme.invalid/v1")),
    )
    .with_dialect(Arc::new(CustomDialect))
    .with_overlay(Arc::new(AcmeOverlay));
    reg.register(Arc::new(plugin));

    let model = ModelInfo::default_for("acme", "acme-reasoner");
    let support = ReasoningSupport {
        supported: true,
        toggle: false,
        effort: Some(vec!["high".to_owned()]),
        budget: None,
    };
    let variants = reg.synthesize_variants(&model, "@acme/ai", Protocol::OpenAiChat, &support);
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0].id, "turbo");

    let discovered_row = {
        let mut m = ModelInfo::default_for("anthropic", "claude-sonnet-4-6");
        m.protocol = Protocol::AnthropicMessages;
        m
    };

    let catalog = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(true)
        .with_discovered_models("anthropic", vec![discovered_row])
        .build()
        .expect("pipeline succeeds");

    // Acme overlay ran cleanly.
    assert!(catalog.resolve("acme/acme-reasoner#turbo").is_ok());
    // Built-in frontier overlay ran cleanly.
    assert!(catalog.model("google", "gemini-4-neon").is_some());
    // Discovered Anthropic model received synthesized thinking variants.
    let claude = catalog
        .model("anthropic", "claude-sonnet-4-6")
        .expect("discovered claude present");
    assert!(claude.variants.iter().any(|v| v.id == "high"));
}

#[test]
fn malibu_builtin_descriptor_and_starter_overlay() {
    let reg = ProviderRegistry::builtin();
    let desc = reg.descriptor("malibu").expect("malibu descriptor");
    assert_eq!(desc.display_name, "Malibu");
    assert_eq!(
        desc.default_package.as_deref(),
        Some("@ai-sdk/openai-compatible")
    );
    assert_eq!(
        desc.default_base_url.as_deref(),
        Some("https://api.malibu.tech/v1")
    );
    assert_eq!(desc.env_vars, vec!["MALIBU_API_KEY"]);
    assert!(desc.builtin_catalog_owner);
    assert!(desc.tos_safe);
    assert_eq!(desc.control_plane_route, None);
    let discovery = desc.discovery.as_ref().expect("malibu discovery spec");
    assert_eq!(
        discovery.api,
        escape_llm::catalog::discovery::DiscoveryApi::OpenAiCompatible
    );
    assert_eq!(discovery.base_url, "https://api.malibu.tech/v1");
    assert_eq!(
        discovery.package.as_deref(),
        Some("@ai-sdk/openai-compatible")
    );
    assert_eq!(
        discovery.auth,
        escape_llm::registry::DiscoveryAuthKind::Bearer
    );

    // Works with empty base catalog and no snapshot/config.
    let catalog = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .build()
        .expect("pipeline builds without snapshot");
    let provider = catalog.provider("malibu").expect("malibu provider");
    assert_eq!(provider.name, "Malibu");
    assert_eq!(provider.env, vec!["MALIBU_API_KEY"]);
    assert_eq!(provider.package, "@ai-sdk/openai-compatible");

    let resolved = catalog
        .resolve("malibu/deepseek-v4.1-flash-1214#high")
        .expect("starter model resolves");
    assert_eq!(resolved.protocol, Protocol::OpenAiChat);
    assert_eq!(resolved.base_url, "https://api.malibu.tech/v1");
    assert_eq!(resolved.model.name, "DeepSeek V4.1 Flash 1214");
    assert_eq!(resolved.model.family.as_deref(), Some("deepseek"));
    assert_eq!(resolved.model.limit.context, 1_048_576);
    assert_eq!(resolved.model.limit.output, 131_072);
    assert!(resolved.model.capabilities.tools);
    assert_eq!(resolved.model.capabilities.input, vec!["text", "image"]);
    assert_eq!(resolved.model.capabilities.output, vec!["text"]);
    assert_eq!(resolved.model.capabilities.temperature, Some(true));
    assert_eq!(
        resolved
            .model
            .compatibility
            .as_deref()
            .and_then(|c| c.reasoning_field.as_deref()),
        Some("reasoning_content")
    );
    assert_eq!(resolved.model.cost.len(), 1);
    assert_eq!(resolved.model.cost[0].input, 0.0);
    assert_eq!(resolved.model.cost[0].output, 0.0);
    assert_eq!(resolved.model.status, escape_llm::ModelStatus::Active);
    assert!(resolved.model.enabled);
    assert_eq!(resolved.model.time.released, 1_797_206_400_000);
    let variant_ids: Vec<&str> = resolved
        .model
        .variants
        .iter()
        .map(|v| v.id.as_str())
        .collect();
    assert_eq!(variant_ids, vec!["low", "medium", "high"]);
    assert_eq!(
        resolved.settings().get("reasoningEffort"),
        Some(&Value::String("high".to_owned()))
    );
}

#[test]
fn malibu_overlay_preserves_preexisting_and_allows_config_override() {
    let reg = ProviderRegistry::builtin();
    // Pre-existing provider & starter model in base catalog are preserved by overlay.
    let mut pre = Catalog::default();
    pre.upsert_provider(escape_llm::ProviderInfo {
        id: "malibu".to_owned(),
        canonical: None,
        name: "Custom Malibu".to_owned(),
        activation: escape_llm::Activation::Enabled,
        package: "@ai-sdk/openai-compatible".to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: vec!["CUSTOM_KEY".to_owned()],
    });
    let mut custom_model = ModelInfo::default_for("malibu", "deepseek-v4.1-flash-1214");
    custom_model.name = "Custom Starter".to_owned();
    custom_model.protocol = Protocol::OpenAiChat;
    pre.upsert_provider_models(vec![custom_model]);
    let preserved = CatalogPipeline::new(&reg)
        .with_base(pre)
        .with_builtins(false)
        .build()
        .expect("pipeline preserves overrides");
    assert_eq!(preserved.provider("malibu").unwrap().name, "Custom Malibu");
    assert_eq!(
        preserved
            .model("malibu", "deepseek-v4.1-flash-1214")
            .unwrap()
            .name,
        "Custom Starter"
    );

    // User config overlay cleanly overrides starter metadata.
    let override_cfg = json!({
        "malibu": {
            "name": "Malibu Override",
            "models": {
                "deepseek-v4.1-flash-1214": {
                    "name": "Override Flash",
                    "limit": { "output": 65_536 }
                }
            }
        }
    });
    let overridden = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .with_user_config(&override_cfg)
        .build()
        .expect("pipeline applies config overlay");
    assert_eq!(
        overridden.provider("malibu").unwrap().name,
        "Malibu Override"
    );
    let m = overridden
        .model("malibu", "deepseek-v4.1-flash-1214")
        .unwrap();
    assert_eq!(m.name, "Override Flash");
    assert_eq!(m.limit.output, 65_536);
}

#[test]
fn opendesign_builtin_descriptor_and_starter_overlay() {
    let reg = ProviderRegistry::builtin();
    assert_eq!(reg.canonical_id("open-design"), "opendesign");

    let desc = reg.descriptor("opendesign").expect("opendesign descriptor");
    assert_eq!(desc.display_name, "OpenDesign");
    assert_eq!(
        desc.default_package.as_deref(),
        Some("@ai-sdk/openai-compatible")
    );
    assert_eq!(
        desc.default_base_url.as_deref(),
        Some("https://amr-link.open-design.ai/v1")
    );
    assert_eq!(desc.env_vars, vec!["OPENDESIGN_API_KEY"]);
    assert!(desc.builtin_catalog_owner);
    assert!(desc.tos_safe);
    assert_eq!(desc.quota.0, QuotaCapability::LiveApi);
    assert_eq!(
        desc.rate_defaults.and_then(|r| r.max_concurrent),
        Some(10),
        "Go plan concurrency default"
    );

    let discovery = desc.discovery.as_ref().expect("opendesign discovery spec");
    assert_eq!(
        discovery.api,
        escape_llm::catalog::discovery::DiscoveryApi::OpenAiCompatible
    );
    assert_eq!(discovery.base_url, "https://amr-link.open-design.ai/v1");
    assert_eq!(
        discovery.package.as_deref(),
        Some("@ai-sdk/openai-compatible")
    );
    assert_eq!(
        discovery.auth,
        escape_llm::registry::DiscoveryAuthKind::Bearer
    );

    let catalog = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .build()
        .expect("pipeline builds without snapshot");
    let provider = catalog.provider("opendesign").expect("opendesign provider");
    assert_eq!(provider.name, "OpenDesign");
    assert_eq!(provider.env, vec!["OPENDESIGN_API_KEY"]);
    assert_eq!(provider.package, "@ai-sdk/openai-compatible");

    for (model_id, expected_name) in [
        ("deepseek-v4.1-flash-1214", "DeepSeek V4.1 Flash 1214"),
        ("deepseek-v4.1-flash", "DeepSeek V4.1 Flash"),
    ] {
        let resolved = catalog
            .resolve(&format!("opendesign/{model_id}#high"))
            .expect("starter model resolves");
        assert_eq!(resolved.protocol, Protocol::OpenAiChat);
        assert_eq!(resolved.base_url, "https://amr-link.open-design.ai/v1");
        assert_eq!(resolved.model.name, expected_name);
        assert_eq!(resolved.model.family.as_deref(), Some("deepseek"));
        assert_eq!(resolved.model.limit.context, 1_050_000);
        assert_eq!(resolved.model.limit.output, 65_536);
        assert!(resolved.model.capabilities.tools);
        assert_eq!(
            resolved
                .model
                .compatibility
                .as_deref()
                .and_then(|c| c.reasoning_field.as_deref()),
            Some("reasoning_content")
        );
        let variant_ids: Vec<&str> = resolved
            .model
            .variants
            .iter()
            .map(|v| v.id.as_str())
            .collect();
        assert_eq!(variant_ids, vec!["low", "medium", "high", "max"]);
        assert_eq!(
            resolved.settings().get("reasoningEffort"),
            Some(&Value::String("high".to_owned()))
        );
    }

    // Verify Kimi K3.2 Flash has Kimi-specific metadata, video input, cost, and always-on reasoning.
    let k32 = catalog
        .resolve("opendesign/k3.2-flash#max")
        .expect("k3.2-flash resolves");
    assert_eq!(k32.protocol, Protocol::OpenAiChat);
    assert_eq!(k32.base_url, "https://amr-link.open-design.ai/v1");
    assert_eq!(k32.model.name, "Kimi K3.2 Flash");
    assert_eq!(k32.model.family.as_deref(), Some("kimi"));
    assert_eq!(k32.model.kind.as_deref(), Some("chat"));
    assert_eq!(k32.model.limit.context, 1_048_576);
    assert_eq!(k32.model.limit.output, 65_536);
    assert!(k32.model.capabilities.tools);
    assert_eq!(k32.model.capabilities.input, vec!["text", "image", "video"]);
    assert_eq!(k32.model.capabilities.output, vec!["text"]);
    assert_eq!(k32.model.capabilities.temperature, Some(true));
    assert_eq!(
        k32.model
            .compatibility
            .as_deref()
            .and_then(|c| c.reasoning_field.as_deref()),
        Some("reasoning_content")
    );
    assert_eq!(k32.model.cost.len(), 1);
    assert!((k32.model.cost[0].input - 0.30).abs() < 1e-9);
    assert!((k32.model.cost[0].output - 1.20).abs() < 1e-9);
    assert!((k32.model.cost[0].cache.read - 0.006).abs() < 1e-9);
    assert_eq!(
        k32.model.time.released,
        escape_llm::parse_release_date("2026-12-20")
    );
    let k32_variants: Vec<&str> = k32.model.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(k32_variants, vec!["low", "high", "max"]);
    assert_eq!(
        k32.settings().get("reasoningEffort"),
        Some(&Value::String("max".to_owned()))
    );
}

#[test]
fn kimi_k3_and_k32_inference_and_nvidia_variant_boundaries() {
    use escape_llm::registry::infer_reasoning_support;

    for id in [
        "kimi-k3",
        "k3.2-flash",
        "k3-2-flash",
        "moonshotai/k3.2-flash",
        "kimi-k3.2-turbo",
    ] {
        let support = infer_reasoning_support("opendesign", id, Protocol::OpenAiChat).expect(id);
        assert!(support.supported, "{id}");
        assert!(!support.toggle, "{id} must be always-on");
        assert_eq!(
            support.effort.as_deref(),
            Some(&["low".to_owned(), "high".to_owned(), "max".to_owned()][..]),
            "{id}"
        );
    }

    for unrelated in ["rk3288", "k3.20-beta", "bk3.2-flash", "kimi-k32", "k3-200"] {
        assert!(
            infer_reasoning_support("opendesign", unrelated, Protocol::OpenAiChat).is_none(),
            "{unrelated} must not false-match kimi k3.2"
        );
    }

    let reg = ProviderRegistry::builtin();
    let support = escape_llm::registry::ReasoningSupport {
        supported: true,
        toggle: false,
        effort: Some(vec!["low".to_owned(), "high".to_owned(), "max".to_owned()]),
        budget: None,
    };
    for id in ["nvidia/k3.2-flash", "nvidia/k3-2-flash", "nvidia/kimi-k3"] {
        let model = ModelInfo::default_for("nvidia", id);
        let variants = reg.synthesize_variants(
            &model,
            "@opencode/ai/providers/nvidia",
            Protocol::OpenAiChat,
            &support,
        );
        let ids: Vec<&str> = variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, vec!["low", "high", "max"], "{id}");
    }
}

#[test]
fn opendesign_overlay_preserves_preexisting_and_allows_config_override() {
    let reg = ProviderRegistry::builtin();
    let mut pre = Catalog::default();
    pre.upsert_provider(escape_llm::ProviderInfo {
        id: "opendesign".to_owned(),
        canonical: None,
        name: "Custom OpenDesign".to_owned(),
        activation: escape_llm::Activation::Enabled,
        package: "@ai-sdk/openai-compatible".to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: vec!["CUSTOM_OD_KEY".to_owned()],
    });
    let mut custom_model = ModelInfo::default_for("opendesign", "deepseek-v4.1-flash");
    custom_model.name = "Custom Flash".to_owned();
    custom_model.protocol = Protocol::OpenAiChat;
    pre.upsert_provider_models(vec![custom_model]);
    let preserved = CatalogPipeline::new(&reg)
        .with_base(pre)
        .with_builtins(false)
        .build()
        .expect("pipeline preserves overrides");
    assert_eq!(
        preserved.provider("opendesign").unwrap().name,
        "Custom OpenDesign"
    );
    assert_eq!(
        preserved
            .model("opendesign", "deepseek-v4.1-flash")
            .unwrap()
            .name,
        "Custom Flash"
    );
    // Sibling starter model is still populated.
    assert!(
        preserved
            .model("opendesign", "deepseek-v4.1-flash-1214")
            .is_some()
    );

    let override_cfg = json!({
        "opendesign": {
            "name": "OpenDesign Go Plus",
            "models": {
                "deepseek-v4.1-flash-1214": {
                    "limit": { "output": 131_072 }
                }
            }
        }
    });
    let overridden = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(false)
        .with_user_config(&override_cfg)
        .build()
        .expect("pipeline applies config overlay");
    assert_eq!(
        overridden.provider("opendesign").unwrap().name,
        "OpenDesign Go Plus"
    );
    assert_eq!(
        overridden
            .model("opendesign", "deepseek-v4.1-flash-1214")
            .unwrap()
            .limit
            .output,
        131_072
    );
}

#[test]
fn frontier_gemini_4_helium_and_output_limits() {
    let reg = ProviderRegistry::builtin();
    let catalog = CatalogPipeline::new(&reg)
        .with_base(Catalog::default())
        .with_builtins(true)
        .build()
        .expect("frontier pipeline succeeds");

    for (provider, expected_name) in [
        ("google", "Gemini 4 Helium"),
        ("google-vertex", "Vertex: Gemini 4 Helium"),
    ] {
        let helium = catalog.model(provider, "gemini-4-helium").expect("helium");
        assert_eq!(helium.name, expected_name);
        assert_eq!(helium.family.as_deref(), Some("gemini"));
        assert_eq!(helium.limit.context, 1_048_576);
        assert_eq!(helium.limit.output, 262_144);
        assert_eq!(helium.time.released, 1_796_083_200_000);
        let efforts: Vec<&str> = helium.variants.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(efforts, vec!["low", "medium", "high", "xhigh"]);

        for id in ["gemini-4-neon", "gemini-4-carbon", "gemini-4-hydrogen"] {
            let model = catalog.model(provider, id).expect(id);
            assert_eq!(model.limit.output, 262_144, "{provider}/{id} output limit");
        }
    }

    assert_eq!(
        catalog
            .model("google", "antigravity-preview-09-2026")
            .unwrap()
            .limit
            .output,
        131_072
    );
    assert_eq!(
        catalog
            .model("google-vertex", "claude-opus-5-5@default")
            .unwrap()
            .limit
            .output,
        131_072
    );
}

#[test]
fn gemini_4_inference_exposes_xhigh_for_helium_hydrogen_neon() {
    for id in [
        "gemini-4-helium",
        "google/gemini-4-hydrogen",
        "gemini-4-neon-preview",
    ] {
        let support = escape_llm::registry::infer_reasoning_support("google", id, Protocol::Gemini)
            .expect(id);
        assert_eq!(
            support.effort.as_deref(),
            Some(
                [
                    "low".to_owned(),
                    "medium".to_owned(),
                    "high".to_owned(),
                    "xhigh".to_owned()
                ]
                .as_slice()
            ),
            "{id}"
        );
    }
    let carbon = escape_llm::registry::infer_reasoning_support(
        "google",
        "gemini-4-carbon",
        Protocol::Gemini,
    )
    .expect("carbon");
    assert_eq!(
        carbon.effort.as_deref(),
        Some(["low".to_owned(), "medium".to_owned(), "high".to_owned()].as_slice())
    );
}

#[test]
fn non_chat_media_and_decision_packages_stay_unsupported() {
    let snapshot = json!({
        "test": {
            "id": "test",
            "name": "Test",
            "env": [],
            "models": {
                "dall-e-3": {
                    "id": "dall-e-3",
                    "type": "image",
                    "name": "DALL-E 3",
                    "api": {
                        "images": {
                            "base_url": "https://api.openai.com/v1",
                            "sdk": {"aisdk": "@ai-sdk/openai/images"}
                        }
                    }
                },
                "text-embedding-3-large": {
                    "id": "text-embedding-3-large",
                    "type": "chat",
                    "name": "Embedding",
                    "api": {
                        "embeddings": {
                            "base_url": "https://api.openai.com/v1",
                            "sdk": {"aisdk": "@ai-sdk/openai/embeddings"}
                        }
                    }
                },
                "decision-engine": {
                    "id": "decision-engine",
                    "type": "decision",
                    "name": "Decision",
                    "api": {
                        "decisions": {
                            "base_url": "https://generativelanguage.googleapis.com/v1beta",
                            "sdk": {"aisdk": "@ai-sdk/google/decisions"}
                        }
                    }
                }
            }
        }
    });

    let catalog = Catalog::from_snapshot(&snapshot.to_string()).expect("snapshot parses");
    for id in ["dall-e-3", "text-embedding-3-large", "decision-engine"] {
        let model = catalog.model("test", id).expect(id);
        assert_eq!(
            model.protocol,
            Protocol::Unsupported,
            "{id} must not be classified as chat"
        );
    }
}

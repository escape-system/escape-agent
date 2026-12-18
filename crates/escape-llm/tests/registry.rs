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

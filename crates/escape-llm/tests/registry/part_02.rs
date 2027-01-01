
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

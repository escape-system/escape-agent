use super::*;
use serde_json::json;

#[test]
fn builtin_catalog_contains_gemini_4_hydrogen() {
    let models = acp_catalog_models(&[]);
    let hydrogen = models
        .iter()
        .find(|m| m.id == "gemini-4-hydrogen")
        .expect("gemini-4-hydrogen present");
    assert_eq!(hydrogen.provider_id, ACP_PROVIDER_ID);
    assert_eq!(hydrogen.name, "Gemini 4 Hydrogen");
    assert_eq!(hydrogen.limit.context, 1_048_576);
    assert!(hydrogen.variants.iter().any(|v| v.id == "xhigh"));
}

#[test]
fn resolve_supports_direct_variant_and_legacy_prefix() {
    let base = Catalog::from_snapshot("{}").expect("empty");
    let resolved = resolve_acp_catalog_model(&base, &[], "antigravity-acp/gemini-4-hydrogen#xhigh")
        .expect("resolved");
    assert_eq!(resolved.provider.id, ACP_PROVIDER_ID);
    assert_eq!(resolved.model.id, "gemini-4-hydrogen");
    assert_eq!(
        resolved.variant.as_ref().map(|v| v.id.as_str()),
        Some("xhigh")
    );

    let legacy =
        resolve_acp_catalog_model(&base, &[], "antigravity-acp/antigravity-gemini-4-hydrogen")
            .expect("legacy alias");
    assert_eq!(legacy.model.id, "gemini-4-hydrogen");
}

#[test]
fn parses_tiered_config_options_and_selects_matching_model() {
    let opts = vec![
        json!({
            "id": "model",
            "category": "model",
            "currentValue": "gemini-2.5-pro",
            "options": [
                { "value": "gemini-4-hydrogen-low", "name": "Gemini 4 Hydrogen (Low)" },
                { "value": "gemini-4-hydrogen-high", "name": "Gemini 4 Hydrogen (High)" },
                { "value": "gemini-4-hydrogen-xhigh", "name": "Gemini 4 Hydrogen (XHigh)" },
                { "value": "gpt-oss-120b-medium", "name": "GPT-OSS 120B (Medium)" }
            ]
        }),
        json!({
            "id": "thought_level",
            "category": "thought_level",
            "currentValue": "medium",
            "options": [
                { "value": "low", "name": "Low" },
                { "value": "high", "name": "High" }
            ]
        }),
    ];
    let parsed = parse_acp_config_models(&opts);
    let h2 = parsed
        .iter()
        .find(|m| m.id == "gemini-4-hydrogen")
        .expect("folded hydrogen");
    assert_eq!(h2.name, "Gemini 4 Hydrogen");
    assert_eq!(
        h2.variants
            .iter()
            .map(|v| v.id.as_str())
            .collect::<Vec<_>>(),
        vec!["low", "high", "xhigh"]
    );
    let oss = parsed
        .iter()
        .find(|m| m.id == "gpt-oss-120b-medium")
        .expect("gpt-oss kept intact");
    assert_eq!(oss.name, "GPT-OSS 120B (Medium)");

    let changes = select_acp_model_configs(&opts, "gemini-4-hydrogen", Some("xhigh"));
    assert_eq!(
        changes,
        vec![("model".to_owned(), "gemini-4-hydrogen-xhigh".to_owned())]
    );
}

#[test]
fn builtin_catalog_includes_gemini_4_helium_and_262k_carbon() {
    let models = acp_catalog_models(&[]);
    let helium = models
        .iter()
        .find(|m| m.id == "gemini-4-helium")
        .expect("gemini-4-helium present");
    assert_eq!(models[0].id, "gemini-4-helium");
    assert_eq!(helium.name, "Gemini 4 Helium");
    assert_eq!(helium.limit.context, 1_048_576);
    assert_eq!(helium.limit.output, 262_144);
    assert_eq!(helium.time.released, 1_796_083_200_000);
    assert_eq!(
        helium
            .variants
            .iter()
            .map(|v| v.id.as_str())
            .collect::<Vec<_>>(),
        vec!["low", "medium", "high", "xhigh"]
    );

    let carbon = models
        .iter()
        .find(|m| m.id == "gemini-4-carbon")
        .expect("gemini-4-carbon present");
    assert_eq!(carbon.limit.output, 262_144);

    let base = Catalog::from_snapshot("{}").expect("empty");
    for (reference, expected_var) in [
        ("antigravity-acp/gemini-4-helium#xhigh", Some("xhigh")),
        ("antigravity-acp/gemini-helium", None),
        ("antigravity-acp/gemini-helium-xhigh", Some("xhigh")),
        ("antigravity-acp/antigravity-gemini-helium#low", Some("low")),
    ] {
        let resolved = resolve_acp_catalog_model(&base, &[], reference).expect("resolved");
        assert_eq!(resolved.model.id, "gemini-4-helium", "{reference}");
        assert_eq!(
            resolved.variant.as_ref().map(|v| v.id.as_str()),
            expected_var,
            "{reference}"
        );
    }
}

#[test]
fn parses_262k_limits_canonical_tier_order_and_xhigh_fallback() {
    let opts = vec![json!({
        "id": "model",
        "category": "model",
        "currentValue": "gemini-2.5-pro",
        "options": [
            { "value": "gemini-4-helium-max", "name": "Gemini 4 Helium (Max)" },
            { "value": "gemini-4-helium-xhigh", "name": "Gemini 4 Helium (Extra High)" },
            { "value": "gemini-4-helium-medium", "name": "Gemini 4 Helium (Medium)" },
            { "value": "gemini-4-helium-low", "name": "Gemini 4 Helium (Low)" },
            { "value": "gemini-4-helium-high", "name": "Gemini 4 Helium (High)" },
            { "value": "gemini-4-helium-minimal", "name": "Gemini 4 Helium (Minimal)" },
            { "value": "gemini-4-helium-extra-low", "name": "Gemini 4 Helium (Extra Low) (Thinking)" },
            { "value": "gemini-4-carbon-high", "name": "Gemini 4 Carbon (High)" },
            { "value": "gemini-4-hydrogen-high", "name": "Gemini 4 Hydrogen (High)" },
            { "value": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)" },
            { "value": "gemini-4-argon-high", "name": "Gemini 4 Argon (High)" }
        ]
    })];
    let parsed = parse_acp_config_models(&opts);
    let helium = parsed
        .iter()
        .find(|m| m.id == "gemini-4-helium")
        .expect("helium");
    assert_eq!(helium.name, "Gemini 4 Helium");
    assert_eq!(helium.limit.output, 262_144);
    assert_eq!(
        helium
            .variants
            .iter()
            .map(|v| v.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "extra-low",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max"
        ]
    );
    for id in ["gemini-4-carbon", "gemini-4-hydrogen", "gemini-4-neon"] {
        assert_eq!(
            parsed.iter().find(|m| m.id == id).expect(id).limit.output,
            262_144,
            "{id}"
        );
    }
    assert_eq!(
        parsed
            .iter()
            .find(|m| m.id == "gemini-4-argon")
            .expect("argon")
            .limit
            .output,
        65_536
    );

    let alias_changes = select_acp_model_configs(&opts, "gemini-helium", Some("xhigh"));
    assert_eq!(
        alias_changes,
        vec![("model".to_owned(), "gemini-4-helium-xhigh".to_owned())]
    );

    let xhigh_only_opts = vec![json!({
        "id": "model",
        "category": "model",
        "currentValue": "gemini-2.5-pro",
        "options": [
            { "value": "gemini-4-helium-xhigh", "name": "Gemini 4 Helium (Extra High)" }
        ]
    })];
    let fallback_changes = select_acp_model_configs(&xhigh_only_opts, "gemini-4-helium", None);
    assert_eq!(
        fallback_changes,
        vec![("model".to_owned(), "gemini-4-helium-xhigh".to_owned())]
    );
}

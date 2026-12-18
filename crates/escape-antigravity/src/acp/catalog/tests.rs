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

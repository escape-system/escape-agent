use super::*;
use crate::models::overlay_catalog_models;
use escape_llm::{Catalog, LlmMessage};

#[test]
fn builds_valid_cloud_code_envelopes_for_gemini4_xhigh_and_claude55() {
    let mut cat = Catalog::from_snapshot("{}").expect("empty");
    overlay_catalog_models(&mut cat, None);
    let cfg = AntigravityConfig::default();

    let h2 = cat
        .resolve("google/antigravity-gemini-4-hydrogen#xhigh")
        .expect("resolve h2 xhigh");
    let mut req_h2 = LlmRequest::new(h2);
    req_h2.messages = vec![LlmMessage::user("hi")];
    let out_h2 = build_cloud_code_request(&req_h2, "proj-1", "ses-1", &cfg, None, None, false, 1);
    assert_eq!(out_h2.envelope["model"], "gemini-4-hydrogen-xhigh");
    assert_eq!(
        out_h2.envelope["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "xhigh"
    );
    assert_eq!(
        out_h2.envelope["request"]["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );

    let opus55 = cat
        .resolve("google/antigravity-claude-opus-5-5#high")
        .expect("resolve opus 5.5 high");
    let mut req_opus = LlmRequest::new(opus55);
    req_opus.messages = vec![LlmMessage::user("hi")];
    let out_opus =
        build_cloud_code_request(&req_opus, "proj-1", "ses-1", &cfg, None, None, false, 1);
    assert_eq!(out_opus.envelope["model"], "claude-opus-5-5-high");
    assert_eq!(
        out_opus.envelope["request"]["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        32768
    );
    assert_eq!(
        out_opus.envelope["request"]["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );
}

#[test]
fn effective_max_output_tokens_is_capped_for_huge_output_models() {
    // Gemini 4 Hydrogen advertises 262,144 output tokens: the default must
    // not forward that enormous budget upstream.
    assert_eq!(effective_max_output_tokens(None, 262_144), 32_768);
    // Explicit smaller values are respected.
    assert_eq!(effective_max_output_tokens(Some(4096), 262_144), 4096);
    // Explicit huge values are clamped to both the model limit and the cap.
    assert_eq!(effective_max_output_tokens(Some(262_144), 262_144), 32_768);
    assert_eq!(effective_max_output_tokens(Some(100_000), 4096), 4096);
    // A model with no advertised limit still gets the floor, capped.
    assert_eq!(effective_max_output_tokens(None, 0), 8192);
    assert_eq!(MAX_OUTPUT_TOKENS_CAP, 32_768);
}

#[test]
fn envelope_caps_hydrogen_output_and_keeps_explicit_smaller_value() {
    let mut cat = Catalog::from_snapshot("{}").expect("empty");
    overlay_catalog_models(&mut cat, None);
    let cfg = AntigravityConfig::default();
    let h2 = cat
        .resolve("google/antigravity-gemini-4-hydrogen#high")
        .expect("resolve h2");

    let mut req = LlmRequest::new(h2.clone());
    req.messages = vec![LlmMessage::user("hi")];
    let out = build_cloud_code_request(&req, "proj", "ses", &cfg, None, None, false, 1);
    assert_eq!(
        out.envelope["request"]["generationConfig"]["maxOutputTokens"],
        32_768
    );

    req.options.max_output_tokens = Some(2048);
    let out = build_cloud_code_request(&req, "proj", "ses", &cfg, None, None, false, 1);
    assert_eq!(
        out.envelope["request"]["generationConfig"]["maxOutputTokens"],
        2048
    );
}

#[test]
fn disabling_synthetic_thought_signatures_removes_only_the_sentinel() {
    let real_sig = "a-real-signature-value-12345678";
    let mut contents = vec![json!({
        "role": "model",
        "parts": [
            { "text": "thinking", "thought": true, "thoughtSignature": crate::constants::SKIP_THOUGHT_SIGNATURE },
            { "text": "answer", "thoughtSignature": real_sig }
        ]
    })];
    remove_synthetic_thought_signatures(&mut contents);
    let parts = contents[0]["parts"].as_array().expect("parts");
    assert_eq!(parts[0].get("thoughtSignature"), None);
    assert_eq!(parts[1]["thoughtSignature"], real_sig);
}

#[test]
fn replays_assistant_reasoning_via_signature_cache_and_updates_variant_tier_and_rejects_svg() {
    use escape_llm::ContentPart;
    use std::sync::Arc;

    let mut sig_cache =
        SignatureCache::load(None, crate::config::SignatureCacheConfig::default(), 1000)
            .expect("cache");
    sig_cache.store(
        "ses_reason",
        "Need to inspect main.rs first.",
        "sig_claude_real_token_1234567890",
        ModelFamily::Claude,
        1000,
    );

    let mut cat = Catalog::from_snapshot("{}").expect("empty");
    overlay_catalog_models(&mut cat, None);
    let mut resolved = cat
        .resolve("google/antigravity-gemini-4-neon#high")
        .expect("resolve neon");
    // Override settings with a lower thinking level and verify actual_model tier updates.
    let mut settings = Map::new();
    settings.insert("thinkingLevel".to_owned(), json!("low"));
    if let Some(var) = resolved.variant.as_mut() {
        var.settings = Some(Arc::new(settings));
    }

    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("check")];
    let cfg = AntigravityConfig::default();
    let out_neon = build_cloud_code_request(&req, "p", "ses", &cfg, None, None, false, 1);
    assert_eq!(out_neon.envelope["model"], "gemini-4-neon-low");

    // GeminiCli -> Antigravity style override restores tier from `-preview`.
    let cli_pro = cat
        .resolve("google/gemini-3.1-pro-preview")
        .expect("cli preview");
    let mut cli_req = LlmRequest::new(cli_pro);
    cli_req.messages = vec![LlmMessage::user("hi")];
    let fallback_ag = build_cloud_code_request(
        &cli_req,
        "p",
        "ses",
        &cfg,
        Some(HeaderStyle::Antigravity),
        None,
        false,
        1,
    );
    assert_eq!(fallback_ag.envelope["model"], "gemini-3.1-pro-high");

    // Claude replays `LlmMessage::reasoning` with recovered signature + omits inline SVG images.
    let claude = cat
        .resolve("google/antigravity-claude-opus-5-5#high")
        .expect("opus");
    let mut claude_req = LlmRequest::new(claude);
    let svg_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    );
    claude_req.messages = vec![
        LlmMessage::user("hi"),
        LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![
                ContentPart::text("Let me check."),
                ContentPart::image("image/png", &svg_b64),
            ],
        )
        .with_reasoning("Need to inspect main.rs first."),
    ];
    let out_claude = build_cloud_code_request(
        &claude_req,
        "p",
        "ses_reason",
        &cfg,
        None,
        Some(&mut sig_cache),
        false,
        1100,
    );
    let assistant_parts = out_claude.envelope["request"]["contents"][1]["parts"]
        .as_array()
        .expect("assistant parts");
    assert_eq!(assistant_parts[0]["thought"], true);
    assert_eq!(
        assistant_parts[0]["thoughtSignature"],
        "sig_claude_real_token_1234567890"
    );
    assert!(!out_claude.envelope.to_string().contains(&svg_b64));
}

#[test]
fn disabling_synthetic_signatures_drops_unrecoverable_thoughts_on_gemini() {
    let mut cat = Catalog::from_snapshot("{}").expect("empty");
    overlay_catalog_models(&mut cat, None);
    let no_syn_cfg = AntigravityConfig {
        disable_synthetic_thought_signature: true,
        ..AntigravityConfig::default()
    };
    let mut gemini_req = LlmRequest::new(
        cat.resolve("google/antigravity-gemini-4-neon#high")
            .expect("neon"),
    );
    gemini_req.messages =
        vec![LlmMessage::assistant("ok").with_reasoning("Uncached thought block")];
    let no_syn = build_cloud_code_request(
        &gemini_req,
        "p",
        "ses_none",
        &no_syn_cfg,
        None,
        None,
        false,
        1,
    );
    let parts = no_syn.envelope["request"]["contents"][0]["parts"]
        .as_array()
        .expect("parts");
    assert!(
        !parts
            .iter()
            .any(|p| p.get("thought").and_then(Value::as_bool) == Some(true))
    );
}

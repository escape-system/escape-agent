use super::*;
use crate::models::overlay_catalog_models;
use oc_llm::{Catalog, LlmMessage};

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

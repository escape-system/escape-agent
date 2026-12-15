use super::*;

#[test]
fn resolves_gemini_and_claude_variants_and_pools() {
    let r1 = resolve_antigravity_model("antigravity-gemini-3.1-pro", Some("low"), false);
    assert_eq!(r1.actual_model, "gemini-3.1-pro-low");
    assert_eq!(r1.header_style, HeaderStyle::Antigravity);
    assert_eq!(r1.thinking, ThinkingMode::GeminiLevel("low".to_owned()));

    let r2 = resolve_antigravity_model("antigravity-gemini-3-flash#high", None, false);
    assert_eq!(r2.actual_model, "gemini-3-flash");
    assert_eq!(r2.thinking, ThinkingMode::GeminiLevel("high".to_owned()));

    let r3 = resolve_antigravity_model("antigravity-claude-opus-4-6-thinking", Some("max"), false);
    assert_eq!(r3.actual_model, "claude-opus-4-6-thinking");
    assert_eq!(r3.family, ModelFamily::Claude);
    assert_eq!(r3.thinking, ThinkingMode::Budget(32768));

    let r4 = resolve_antigravity_model("gemini-2.5-flash", None, false);
    assert_eq!(r4.actual_model, "gemini-2.5-flash");
    assert_eq!(r4.header_style, HeaderStyle::GeminiCli);

    let h2_xhigh = resolve_antigravity_model("antigravity-gemini-4-hydrogen", Some("xhigh"), false);
    assert_eq!(h2_xhigh.actual_model, "gemini-4-hydrogen-xhigh");
    assert_eq!(h2_xhigh.family, ModelFamily::Gemini);
    assert_eq!(h2_xhigh.header_style, HeaderStyle::Antigravity);
    assert_eq!(
        h2_xhigh.thinking,
        ThinkingMode::GeminiLevel("xhigh".to_owned())
    );

    let h2_extra = resolve_antigravity_model("antigravity-gemini-4-hydrogen#extra", None, false);
    assert_eq!(h2_extra.actual_model, "gemini-4-hydrogen-xhigh");
    assert_eq!(
        h2_extra.thinking,
        ThinkingMode::GeminiLevel("xhigh".to_owned())
    );

    let argon_med = resolve_antigravity_model("antigravity-gemini-4-argon", Some("medium"), false);
    assert_eq!(argon_med.actual_model, "gemini-4-argon-medium");
    assert_eq!(
        argon_med.thinking,
        ThinkingMode::GeminiLevel("medium".to_owned())
    );

    let flash38 = resolve_antigravity_model("antigravity-gemini-3.8-flash", Some("high"), false);
    assert_eq!(flash38.actual_model, "gemini-3.8-flash-high");
    assert_eq!(
        flash38.thinking,
        ThinkingMode::GeminiLevel("high".to_owned())
    );

    let opus55 = resolve_antigravity_model("antigravity-claude-opus-5-5", Some("high"), false);
    assert_eq!(opus55.actual_model, "claude-opus-5-5-high");
    assert_eq!(opus55.family, ModelFamily::Claude);
    assert_eq!(opus55.thinking, ThinkingMode::Budget(32768));

    let sonnet55 = resolve_antigravity_model("antigravity-claude-sonnet-5-5", None, false);
    assert_eq!(sonnet55.actual_model, "claude-sonnet-5-5-medium");
    assert_eq!(sonnet55.family, ModelFamily::Claude);
    assert_eq!(sonnet55.thinking, ThinkingMode::Budget(16384));

    let oss = resolve_antigravity_model("antigravity-gpt-oss-120b-medium", None, false);
    assert_eq!(oss.actual_model, "gpt-oss-120b-medium");
    assert_eq!(oss.header_style, HeaderStyle::Antigravity);
    assert_eq!(oss.thinking, ThinkingMode::Disabled);

    let neon = resolve_antigravity_model("antigravity-gemini-4-neon", Some("xhigh"), false);
    assert_eq!(neon.actual_model, "gemini-4-neon-xhigh");
    assert_eq!(neon.thinking, ThinkingMode::GeminiLevel("xhigh".to_owned()));

    let carbon = resolve_antigravity_model("antigravity-gemini-4-carbon", Some("low"), false);
    assert_eq!(carbon.actual_model, "gemini-4-carbon-low");
    assert_eq!(carbon.thinking, ThinkingMode::GeminiLevel("low".to_owned()));
}

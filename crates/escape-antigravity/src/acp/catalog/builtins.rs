//! Built-in official Antigravity ACP provider and frontier model definitions.

use std::collections::{BTreeMap, BTreeSet};

use escape_llm::{
    Activation, Capabilities, Cost, Limit, ModelInfo, ModelStatus, ModelTime, Protocol,
    ProviderInfo, Variant,
};

/// Canonical provider identifier for the official ToS-safe Antigravity ACP runtime.
pub const ACP_PROVIDER_ID: &str = "antigravity-acp";

/// Human-readable provider display name shown in pickers and Settings -> Models.
pub const ACP_PROVIDER_NAME: &str = "Google Antigravity (ACP)";

// Release dates as UTC epoch milliseconds (keeps recent frontier ACP models fresh).
const RELEASE_2026_12: i64 = 1_796_083_200_000;
const RELEASE_2026_11: i64 = 1_793_491_200_000;
const RELEASE_2026_09: i64 = 1_788_220_800_000;
const RELEASE_2026_07: i64 = 1_782_864_000_000;
const RELEASE_2026_03: i64 = 1_772_323_200_000;
const RELEASE_2026_01: i64 = 1_767_225_600_000;

#[derive(Clone, Copy)]
struct AcpModelSpec {
    id: &'static str,
    name: &'static str,
    family: &'static str,
    context: u64,
    output: u64,
    released: i64,
    variants: &'static [&'static str],
}

const fn spec(
    id: &'static str,
    name: &'static str,
    family: &'static str,
    context: u64,
    output: u64,
    released: i64,
    variants: &'static [&'static str],
) -> AcpModelSpec {
    AcpModelSpec {
        id,
        name,
        family,
        context,
        output,
        released,
        variants,
    }
}

const ACP_BUILTIN_MODELS: &[AcpModelSpec] = &[
    spec(
        "gemini-4-helium",
        "Gemini 4 Helium",
        "gemini",
        1_048_576,
        262_144,
        RELEASE_2026_12,
        &["low", "medium", "high", "xhigh"],
    ),
    spec(
        "gemini-4-hydrogen",
        "Gemini 4 Hydrogen",
        "gemini",
        1_048_576,
        262_144,
        RELEASE_2026_11,
        &["low", "medium", "high", "xhigh"],
    ),
    spec(
        "gemini-4-neon",
        "Gemini 4 Neon",
        "gemini",
        1_048_576,
        262_144,
        RELEASE_2026_11,
        &["low", "medium", "high", "xhigh"],
    ),
    spec(
        "gemini-4-argon",
        "Gemini 4 Argon",
        "gemini",
        1_048_576,
        65_536,
        RELEASE_2026_11,
        &["low", "medium", "high"],
    ),
    spec(
        "gemini-4-carbon",
        "Gemini 4 Carbon",
        "gemini",
        1_048_576,
        262_144,
        RELEASE_2026_11,
        &["low", "medium", "high"],
    ),
    spec(
        "gemini-3.8-flash",
        "Gemini 3.8 Flash",
        "gemini",
        1_048_576,
        65_536,
        RELEASE_2026_09,
        &["low", "medium", "high"],
    ),
    spec(
        "gemini-3.5-flash-lite",
        "Gemini 3.5 Flash Lite",
        "gemini",
        1_048_576,
        65_536,
        RELEASE_2026_07,
        &["extra-low", "low", "medium", "high"],
    ),
    spec(
        "claude-opus-5-5",
        "Claude Opus 5.5",
        "claude",
        1_000_000,
        128_000,
        RELEASE_2026_11,
        &["low", "medium", "high", "max"],
    ),
    spec(
        "claude-sonnet-5-5",
        "Claude Sonnet 5.5",
        "claude",
        1_000_000,
        128_000,
        RELEASE_2026_11,
        &["low", "medium", "high", "max"],
    ),
    spec(
        "claude-opus-4-6",
        "Claude Opus 4.6",
        "claude",
        1_000_000,
        128_000,
        RELEASE_2026_03,
        &["low", "medium", "high"],
    ),
    spec(
        "claude-sonnet-4-6",
        "Claude Sonnet 4.6",
        "claude",
        1_000_000,
        128_000,
        RELEASE_2026_03,
        &["low", "medium", "high"],
    ),
    spec(
        "gpt-oss-120b-medium",
        "GPT-OSS 120B (Medium)",
        "gpt-oss",
        131_072,
        32_768,
        RELEASE_2026_07,
        &[],
    ),
    spec(
        "gemini-3.1-pro",
        "Gemini 3.1 Pro",
        "gemini",
        1_048_576,
        65_535,
        RELEASE_2026_01,
        &["low", "high"],
    ),
    spec(
        "gemini-3-flash",
        "Gemini 3 Flash",
        "gemini",
        1_048_576,
        65_536,
        RELEASE_2026_01,
        &["minimal", "low", "medium", "high"],
    ),
    spec(
        "gemini-2.5-pro",
        "Gemini 2.5 Pro",
        "gemini",
        1_048_576,
        65_535,
        RELEASE_2026_01,
        &["low", "high"],
    ),
    spec(
        "gemini-2.5-flash",
        "Gemini 2.5 Flash",
        "gemini",
        1_048_576,
        65_536,
        RELEASE_2026_01,
        &["low", "medium", "high"],
    ),
];

/// Returns catalog provider metadata for `"antigravity-acp"` (`canonical: "google"`).
#[must_use]
pub fn acp_provider_info() -> ProviderInfo {
    ProviderInfo {
        id: ACP_PROVIDER_ID.to_owned(),
        canonical: Some("google".to_owned()),
        name: ACP_PROVIDER_NAME.to_owned(),
        activation: Activation::Auto,
        package: ACP_PROVIDER_ID.to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: Vec::new(),
    }
}

fn spec_to_model_info(spec: &AcpModelSpec) -> ModelInfo {
    ModelInfo {
        id: escape_llm::SharedStr::intern(spec.id),
        model_id: escape_llm::SharedStr::intern(spec.id),
        provider_id: escape_llm::SharedStr::intern(ACP_PROVIDER_ID),
        canonical: Some(escape_llm::SharedStr::intern(&format!(
            "google/{}",
            spec.id
        ))),
        kind: Some(escape_llm::SharedStr::intern("chat")),
        name: escape_llm::SharedStr::intern(spec.name),
        family: Some(escape_llm::SharedStr::intern(spec.family)),
        compatibility: None,
        package: Some(escape_llm::SharedStr::intern(ACP_PROVIDER_ID)),
        settings: None,
        headers: None,
        body: None,
        capabilities: std::sync::Arc::new(Capabilities {
            tools: true,
            input: vec![
                escape_llm::SharedStr::intern("text"),
                escape_llm::SharedStr::intern("image/png"),
                escape_llm::SharedStr::intern("image/jpeg"),
                escape_llm::SharedStr::intern("image/webp"),
                escape_llm::SharedStr::intern("application/pdf"),
            ],
            output: vec![escape_llm::SharedStr::intern("text")],
            temperature: Some(true),
        }),
        variants: std::sync::Arc::new(
            spec.variants
                .iter()
                .map(|id| Variant {
                    id: escape_llm::SharedStr::intern(id),
                    ..Variant::default()
                })
                .collect(),
        ),
        time: ModelTime {
            released: spec.released,
        },
        cost: std::sync::Arc::new(vec![Cost::default()]),
        status: ModelStatus::Active,
        enabled: true,
        limit: Limit {
            context: spec.context,
            input: None,
            output: spec.output,
        },
        protocol: Protocol::Unsupported,
    }
}

/// Builds the full Antigravity ACP model list, merging built-in specifications
/// with any models dynamically discovered from live `session/new` payloads.
#[must_use]
pub fn acp_catalog_models(discovered: &[ModelInfo]) -> Vec<ModelInfo> {
    let mut ordered: Vec<ModelInfo> = ACP_BUILTIN_MODELS.iter().map(spec_to_model_info).collect();
    let mut by_id: BTreeMap<String, usize> = ordered
        .iter()
        .enumerate()
        .map(|(idx, m)| (m.id.as_str().to_owned(), idx))
        .collect();

    for extra in discovered {
        if let Some(&pos) = by_id.get(extra.id.as_str()) {
            if !extra.variants.is_empty() {
                let mut seen: BTreeSet<String> = ordered[pos]
                    .variants
                    .iter()
                    .map(|v| v.id.as_str().to_owned())
                    .collect();
                for variant in extra.variants.iter() {
                    if seen.insert(variant.id.as_str().to_owned()) {
                        std::sync::Arc::make_mut(&mut ordered[pos].variants).push(variant.clone());
                    }
                }
            }
        } else {
            let idx = ordered.len();
            by_id.insert(extra.id.as_str().to_owned(), idx);
            ordered.push(extra.clone());
        }
    }
    ordered
}

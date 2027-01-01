use std::sync::Arc;

use reqwest::Client;
use serde_json::{Map, Value};

use super::super::time::parse_release_date;
use super::super::variants::{ReasoningSupport, variants_for};
use super::super::{Activation, Cost, CostCache, ModelInfo, Protocol, ProviderInfo};
use super::{NOUS_BASE_URL, NOUS_PROVIDER_ID, fetch_live, nous_models_url, parse_nous_models};
use crate::error::LlmError;

/// Built-in `nous` (Nous Research) provider descriptor.
#[must_use]
pub fn default_nous_provider() -> ProviderInfo {
    let mut settings = Map::new();
    settings.insert(
        "baseURL".to_owned(),
        Value::String(NOUS_BASE_URL.to_owned()),
    );
    ProviderInfo {
        id: NOUS_PROVIDER_ID.to_owned(),
        canonical: Some(NOUS_PROVIDER_ID.to_owned()),
        name: "Nous Research".to_owned(),
        activation: Activation::Auto,
        package: "@ai-sdk/openai-compatible".to_owned(),
        compatibility: None,
        settings: Some(Arc::new(settings)),
        headers: None,
        body: None,
        env: vec!["NOUS_API_KEY".to_owned()],
    }
}

/// Starter offline model definitions for `nous` (Nous Research), used before
/// a live fetch populates the full catalog cache.
#[must_use]
pub fn default_nous_models() -> Vec<ModelInfo> {
    vec![
        starter_nous_model(&StarterNousModel {
            id: "google/gemini-4-hydrogen",
            name: "Google: Gemini 4 Hydrogen",
            context: 1_048_576,
            output: 943_718,
            input_modalities: &["text", "image", "pdf", "audio", "video"],
            cost: Cost {
                input: 1.5,
                output: 7.5,
                cache: CostCache {
                    read: 0.075,
                    write: 0.0833,
                },
                ..Cost::default()
            },
            efforts: &["low", "medium", "high", "xhigh", "max"],
        }),
        starter_nous_model(&StarterNousModel {
            id: "deepseek/deepseek-v4.1-flash-1017",
            name: "DeepSeek: DeepSeek V4.1 Flash 1017",
            context: 1_048_576,
            output: 393_216,
            input_modalities: &["text", "image"],
            cost: Cost {
                input: 0.15,
                output: 0.60,
                cache: CostCache {
                    read: 0.003,
                    write: 0.0,
                },
                ..Cost::default()
            },
            efforts: &["low", "medium", "high", "max"],
        }),
        starter_nous_model(&StarterNousModel {
            id: "deepseek/deepseek-v4-pro",
            name: "DeepSeek: DeepSeek V4 Pro 0423",
            context: 1_048_576,
            output: 393_216,
            input_modalities: &["text"],
            cost: Cost {
                input: 0.94,
                output: 1.89,
                cache: CostCache {
                    read: 0.08,
                    write: 0.0,
                },
                ..Cost::default()
            },
            efforts: &["low", "medium", "high", "max"],
        }),
        starter_nous_model(&StarterNousModel {
            id: "qwen/qwen4-max",
            name: "Qwen: Qwen4 Max",
            context: 1_000_000,
            output: 131_072,
            input_modalities: &["text", "image", "video"],
            cost: Cost {
                input: 1.425,
                output: 4.275,
                cache: CostCache {
                    read: 0.0713,
                    write: 1.7813,
                },
                ..Cost::default()
            },
            efforts: &["low", "medium", "high", "max"],
        }),
        starter_nous_model(&StarterNousModel {
            id: "qwen/qwen4-max:free",
            name: "Qwen: Qwen4 Max (free)",
            context: 1_000_000,
            output: 131_072,
            input_modalities: &["text", "image", "video"],
            cost: Cost::default(),
            efforts: &["low", "medium", "high", "max"],
        }),
        starter_nous_model(&StarterNousModel {
            id: "anthropic/claude-sonnet-5.5",
            name: "Anthropic: Claude Sonnet 5.5",
            context: 1_000_000,
            output: 128_000,
            input_modalities: &["text", "image"],
            cost: Cost {
                input: 2.0,
                output: 10.0,
                cache: CostCache {
                    read: 0.1,
                    write: 2.5,
                },
                ..Cost::default()
            },
            efforts: &["low", "medium", "high", "xhigh", "max"],
        }),
    ]
}

struct StarterNousModel<'a> {
    id: &'a str,
    name: &'a str,
    context: u64,
    output: u64,
    input_modalities: &'a [&'a str],
    cost: Cost,
    efforts: &'a [&'a str],
}

fn base_nous_model(id: &str, name: &str) -> ModelInfo {
    let mut settings = Map::new();
    settings.insert(
        "baseURL".to_owned(),
        Value::String(NOUS_BASE_URL.to_owned()),
    );
    let mut model = ModelInfo::default_for(NOUS_PROVIDER_ID, id);
    model.name = crate::catalog::SharedStr::intern(name);
    model.package = Some(crate::catalog::SharedStr::intern(
        "@ai-sdk/openai-compatible",
    ));
    model.protocol = Protocol::OpenAiChat;
    model.settings = Some(Arc::new(settings));
    model
}

fn starter_nous_model(spec: &StarterNousModel<'_>) -> ModelInfo {
    let mut model = base_nous_model(spec.id, spec.name);
    model.limit.context = spec.context;
    model.limit.output = spec.output;
    let capabilities = Arc::make_mut(&mut model.capabilities);
    capabilities.input = spec
        .input_modalities
        .iter()
        .map(|entry| crate::catalog::SharedStr::intern(entry))
        .collect();
    capabilities.output = vec![crate::catalog::SharedStr::intern("text")];
    capabilities.tools = true;
    model.cost = Arc::new(vec![spec.cost]);
    let support = ReasoningSupport {
        supported: true,
        toggle: false,
        effort: Some(
            spec.efforts
                .iter()
                .map(|effort| (*effort).to_owned())
                .collect(),
        ),
        budget: None,
    };
    let package = model
        .package
        .as_deref()
        .unwrap_or("@ai-sdk/openai-compatible");
    model.variants = Arc::new(variants_for(
        &model,
        package,
        Protocol::OpenAiChat,
        &support,
    ));
    model
}

pub(super) fn default_google_frontier_models() -> Vec<ModelInfo> {
    let base_url = "https://generativelanguage.googleapis.com/v1beta";
    let mut neon = gemini_frontier_model(
        "google",
        "gemini-4-neon",
        "Gemini 4 Neon",
        base_url,
        Protocol::Gemini,
        262_144,
        &["text", "image", "pdf", "audio", "video"],
        Cost {
            input: 3.0,
            output: 15.0,
            cache: CostCache {
                read: 0.15,
                write: 0.0,
            },
            ..Cost::default()
        },
        &["low", "medium", "high", "xhigh"],
    );
    neon.family = Some(crate::catalog::SharedStr::intern("gemini"));

    let carbon = gemini_frontier_model(
        "google",
        "gemini-4-carbon",
        "Gemini 4 Carbon",
        base_url,
        Protocol::Gemini,
        262_144,
        &["text", "image", "pdf", "audio", "video"],
        Cost {
            input: 4.0,
            output: 20.0,
            cache: CostCache {
                read: 0.20,
                write: 0.0,
            },
            ..Cost::default()
        },
        &["low", "medium", "high", "xhigh"],
    );
    let hydrogen = gemini_frontier_model(
        "google",
        "gemini-4-hydrogen",
        "Gemini 4 Hydrogen",
        base_url,
        Protocol::Gemini,
        262_144,
        &["text", "image", "pdf", "audio", "video"],
        Cost {
            input: 1.50,
            output: 7.50,
            cache: CostCache {
                read: 0.075,
                write: 0.0,
            },
            ..Cost::default()
        },
        &["low", "medium", "high", "xhigh"],
    );
    let helium = helium_frontier_model("google", "Gemini 4 Helium", base_url);
    let antigravity_managed = gemini_frontier_model(
        "google",
        "antigravity-preview-09-2026",
        "Antigravity Managed Agent (Interactions API)",
        base_url,
        Protocol::GeminiInteractions,
        131_072,
        &["text", "image", "pdf"],
        Cost {
            input: 3.0,
            output: 15.0,
            cache: CostCache {
                read: 0.15,
                write: 0.0,
            },
            ..Cost::default()
        },
        &["low", "medium", "high", "xhigh"],
    );
    vec![neon, carbon, hydrogen, helium, antigravity_managed]
}

fn helium_frontier_model(provider_id: &str, name: &str, base_url: &str) -> ModelInfo {
    let mut helium = gemini_frontier_model(
        provider_id,
        "gemini-4-helium",
        name,
        base_url,
        Protocol::Gemini,
        262_144,
        &["text", "image", "pdf", "audio", "video"],
        Cost::default(),
        &["low", "medium", "high", "xhigh"],
    );
    helium.family = Some(crate::catalog::SharedStr::intern("gemini"));
    helium.time.released = parse_release_date("2026-12-01");
    helium
}

pub(super) fn default_vertex_frontier_models() -> Vec<ModelInfo> {
    let gemini_base = "https://${GOOGLE_VERTEX_ENDPOINT}/v1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}/publishers/google";
    let anthropic_base = "https://${GOOGLE_VERTEX_ENDPOINT}/v1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}/publishers/anthropic/models";
    vec![
        gemini_frontier_model(
            "google-vertex",
            "gemini-4-neon",
            "Vertex: Gemini 4 Neon",
            gemini_base,
            Protocol::Gemini,
            262_144,
            &["text", "image", "pdf", "audio", "video"],
            cost_band(3.0, 15.0, 0.15, 0.0),
            &["low", "medium", "high", "xhigh"],
        ),
        gemini_frontier_model(
            "google-vertex",
            "gemini-4-carbon",
            "Vertex: Gemini 4 Carbon",
            gemini_base,
            Protocol::Gemini,
            262_144,
            &["text", "image", "pdf", "audio", "video"],
            cost_band(4.0, 20.0, 0.20, 0.0),
            &["low", "medium", "high", "xhigh"],
        ),
        gemini_frontier_model(
            "google-vertex",
            "gemini-4-hydrogen",
            "Vertex: Gemini 4 Hydrogen",
            gemini_base,
            Protocol::Gemini,
            262_144,
            &["text", "image", "pdf", "audio", "video"],
            cost_band(1.50, 7.50, 0.075, 0.0),
            &["low", "medium", "high", "xhigh"],
        ),
        helium_frontier_model("google-vertex", "Vertex: Gemini 4 Helium", gemini_base),
        gemini_frontier_model(
            "google-vertex",
            "claude-opus-5-5@default",
            "Vertex: Claude Opus 5.5",
            anthropic_base,
            Protocol::AnthropicMessages,
            131_072,
            &["text", "image", "pdf"],
            cost_band(4.0, 20.0, 0.20, 5.0),
            &["low", "medium", "high", "xhigh", "max"],
        ),
        gemini_frontier_model(
            "google-vertex",
            "claude-sonnet-5-5@default",
            "Vertex: Claude Sonnet 5.5",
            anthropic_base,
            Protocol::AnthropicMessages,
            131_072,
            &["text", "image", "pdf"],
            cost_band(2.0, 10.0, 0.10, 2.5),
            &["low", "medium", "high", "xhigh", "max"],
        ),
    ]
}

fn cost_band(input: f64, output: f64, read: f64, write: f64) -> Cost {
    Cost {
        input,
        output,
        cache: CostCache { read, write },
        ..Cost::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn gemini_frontier_model(
    provider_id: &str,
    id: &str,
    name: &str,
    base_url: &str,
    protocol: Protocol,
    output_limit: u64,
    input_modalities: &[&str],
    cost: Cost,
    efforts: &[&str],
) -> ModelInfo {
    let mut settings = Map::new();
    settings.insert("baseURL".to_owned(), Value::String(base_url.to_owned()));
    if provider_id == "google-vertex" && protocol == Protocol::AnthropicMessages {
        settings.insert("vertex".to_owned(), Value::Bool(true));
    }
    let mut model = ModelInfo::default_for(provider_id, id);
    model.name = crate::catalog::SharedStr::intern(name);
    model.protocol = protocol;
    model.package = Some(crate::catalog::SharedStr::intern(match protocol {
        Protocol::AnthropicMessages => "@ai-sdk/google-vertex/anthropic",
        _ => "@ai-sdk/google",
    }));
    model.limit.context = 1_048_576;
    model.limit.output = output_limit;
    let capabilities = Arc::make_mut(&mut model.capabilities);
    capabilities.tools = true;
    capabilities.input = input_modalities
        .iter()
        .map(|m| crate::catalog::SharedStr::intern(m))
        .collect();
    capabilities.output = vec![crate::catalog::SharedStr::intern("text")];
    model.cost = Arc::new(vec![cost]);
    model.settings = Some(Arc::new(settings));
    let support = ReasoningSupport {
        supported: true,
        toggle: false,
        effort: Some(efforts.iter().map(|e| (*e).to_owned()).collect()),
        budget: None,
    };
    let package = model.package.as_deref().unwrap_or("@ai-sdk/google");
    model.variants = Arc::new(variants_for(&model, package, protocol, &support));
    model
}

/// Fetch the live Nous Research model list, returning `(raw_body, models)`.
pub async fn fetch_nous_models_with_body(
    client: &Client,
    url: &str,
) -> Result<(String, Vec<ModelInfo>), LlmError> {
    let body = fetch_live(client, url).await?;
    let models = parse_nous_models(&body)?;
    Ok((body, models))
}

/// Fetch the live Nous Research model list from an explicit URL.
pub async fn fetch_nous_models(client: &Client, url: &str) -> Result<Vec<ModelInfo>, LlmError> {
    fetch_nous_models_with_body(client, url)
        .await
        .map(|(_, models)| models)
}

/// [`fetch_nous_models_with_body`] against [`nous_models_url`].
pub async fn fetch_nous_models_now(client: &Client) -> Result<(String, Vec<ModelInfo>), LlmError> {
    fetch_nous_models_with_body(client, &nous_models_url()).await
}

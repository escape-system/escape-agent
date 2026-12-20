use escape_llm::{Activation, Catalog, LlmError, ModelStatus, Protocol};
use serde_json::json;
use std::time::Instant;

use crate::{assert_close, catalog};

#[test]
fn parses_and_resolves_models() {
    let catalog = catalog();
    assert_eq!(catalog.providers().len(), 1);
    assert_eq!(catalog.models().len(), 3);

    let alpha = catalog.resolve("test/alpha").unwrap();
    assert_eq!(alpha.model.name, "Alpha");
    assert_eq!(alpha.model.status, ModelStatus::Beta);
    assert_eq!(alpha.protocol, Protocol::OpenAiChat);
    assert_eq!(alpha.model.limit.context, 100_000);
    assert_close(alpha.model.cost[0].input, 1.0);
    assert_close(alpha.model.cost[0].cache.write, 1.25);

    let claude = catalog.resolve("test/claude-sonnet-4-5").unwrap();
    assert_eq!(claude.protocol, Protocol::AnthropicMessages);
    let gemini = catalog.resolve("test/gemini-pro").unwrap();
    assert_eq!(gemini.protocol, Protocol::Gemini);

    assert_eq!(claude.model.capabilities.input, vec!["text".to_string()]);
    assert_eq!(
        alpha
            .model
            .capabilities
            .input
            .iter()
            .filter(|kind| kind.as_str() == "pdf")
            .count(),
        1
    );
}

#[test]
fn variants_are_derived_and_resolved() {
    let catalog = catalog();
    let alpha = catalog.resolve("test/alpha").unwrap();
    let ids: Vec<&str> = alpha
        .model
        .variants
        .iter()
        .map(|variant| variant.id.as_str())
        .collect();
    assert_eq!(ids, vec!["low", "high"]);
    let variant = catalog.resolve("test/alpha#high").unwrap();
    assert_eq!(variant.variant.unwrap().id, "high");

    let claude = catalog.resolve("test/claude-sonnet-4-5").unwrap();
    let ids: Vec<&str> = claude
        .model
        .variants
        .iter()
        .map(|variant| variant.id.as_str())
        .collect();
    assert_eq!(ids, vec!["high", "max"]);

    let unknown = catalog.resolve("test/alpha#max").unwrap_err();
    assert!(matches!(unknown, LlmError::UnknownVariant { .. }));
    assert!(unknown.to_string().contains("low, high"));

    // `#default` is the explicit "no variant": upstream normalizes it to an
    // unset selection instead of failing the lookup.
    let default = catalog.resolve("test/alpha#default").unwrap();
    assert!(default.variant.is_none());
    assert_eq!(default.model_id(), "alpha");
}

#[test]
fn unknown_references_name_candidates() {
    let catalog = catalog();
    let provider = catalog.resolve("tes/alpha").unwrap_err();
    assert!(matches!(provider, LlmError::UnknownProvider { .. }));
    assert!(provider.to_string().contains("test"));

    let model = catalog.resolve("test/alp").unwrap_err();
    assert!(matches!(model, LlmError::UnknownModel { .. }));
    assert!(model.to_string().contains("test/alpha"));

    let syntax = catalog.resolve("nope").unwrap_err();
    assert!(matches!(syntax, LlmError::InvalidReference { .. }));
}

#[test]
fn config_overlay_applies_all_supported_fields() {
    let config = json!({
        "test": {
            "name": "Renamed Provider",
            "package": "@opencode/ai/providers/openai-compatible",
            "activation": "enabled",
            "settings": {"baseURL": "http://127.0.0.1:9/v1", "custom": {"a": 1}},
            "headers": {"x-test": "yes"},
            "body": {"metadata": {"trace": true}},
            "models": {
                "alpha": {
                    "name": "Alpha Custom",
                    "modelID": "alpha-v2",
                    "disabled": true,
                    "limit": {"context": 1234},
                    "headers": {"x-model": "m"},
                    "body": {"temperature": 0.2}
                },
                "new-model": {
                    "name": "New Model",
                    "capabilities": {"tools": true, "input": ["text"], "output": ["text"]},
                    "limit": {"context": 10, "output": 5},
                    "cost": {"input": 1, "output": 2, "cache": {"read": 0.5, "write": 0.25}}
                }
            }
        }
    });
    let mut catalog = catalog();
    catalog.apply_config(&config).unwrap();

    let provider = catalog.provider("test").unwrap();
    assert_eq!(provider.name, "Renamed Provider");
    assert_eq!(provider.activation, Activation::Enabled);
    assert_eq!(provider.headers.as_ref().unwrap()["x-test"], "yes");

    let alpha = catalog.resolve("test/alpha").unwrap();
    assert!(!alpha.model.enabled);
    assert_eq!(alpha.model.name, "Alpha Custom");
    assert_eq!(alpha.model.model_id, "alpha-v2");
    assert_eq!(alpha.model.limit.context, 1234);
    assert_eq!(alpha.base_url, "http://127.0.0.1:9/v1");
    assert_eq!(alpha.headers()["x-model"], "m");
    assert_eq!(alpha.body().get("metadata"), Some(&json!({"trace": true})));
    assert_eq!(alpha.body().get("temperature"), Some(&json!(0.2)));

    let new_model = catalog.resolve("test/new-model").unwrap();
    assert_eq!(new_model.model.name, "New Model");
    assert!(new_model.model.enabled);
    assert_close(new_model.model.cost[0].cache.read, 0.5);
    assert_eq!(new_model.protocol, Protocol::OpenAiChat);
}

#[test]
fn v1_catalog_is_converted() {
    let v1 = r#"{
      "legacy": {
        "id": "legacy",
        "name": "Legacy",
        "env": [],
        "npm": "@ai-sdk/openai-compatible",
        "api": "http://legacy.invalid",
        "models": {
          "old": {
            "id": "old",
            "name": "Old",
            "release_date": "2024-01-01",
            "reasoning": true,
            "reasoning_options": [{"type": "effort", "values": ["low", "high"]}],
            "tool_call": true,
            "temperature": true,
            "cost": {"input": 1, "output": 2, "cache_read": 0.1},
            "limit": {"context": 8192, "output": 2048},
            "provider": {"npm": "@ai-sdk/openai-compatible"}
          }
        }
      }
    }"#;
    let catalog = Catalog::from_snapshot(v1).unwrap();
    let model = catalog.resolve("legacy/old").unwrap();
    assert_eq!(model.protocol, Protocol::OpenAiChat);
    assert_eq!(model.base_url, "http://legacy.invalid");
    assert_eq!(model.model.limit.context, 8192);
    assert_close(model.model.cost[0].output, 2.0);
    assert_close(model.model.cost[0].cache.read, 0.1);
    let ids: Vec<&str> = model
        .model
        .variants
        .iter()
        .map(|variant| variant.id.as_str())
        .collect();
    assert_eq!(ids, vec!["low", "high"]);
}

#[test]
fn embedded_snapshot_parses_within_a_second() {
    let start = Instant::now();
    let catalog = Catalog::from_snapshot(escape_llm::catalog::EMBEDDED_SNAPSHOT).unwrap();
    let elapsed = start.elapsed();
    let budget_ms = if cfg!(debug_assertions) { 2_500 } else { 1_000 };
    assert!(
        elapsed.as_millis() < budget_ms,
        "embedded snapshot took {elapsed:?} (budget {budget_ms}ms)"
    );
    assert!(catalog.providers().len() > 100);
    assert!(catalog.models().len() > 1_000);
    let model = catalog.resolve("anthropic/claude-sonnet-4-5").unwrap();
    assert_eq!(model.protocol, Protocol::AnthropicMessages);
    assert!(!model.model.variants.is_empty());
    assert!(catalog.resolve("openai/gpt-5").is_ok());
    assert_eq!(catalog.provider("google").unwrap().name, "Google");
}

/// Regression: newer `opencode-go` catalog entries must reach the picker.
///
/// `hy4-flash-free` was missing from the embedded snapshot, so the chat picker
/// could not offer it even though the live models.dev catalog published it.
/// The entry also has to keep the OpenAI-compatible wire route: a free tier is
/// only usable if `LlmClient` talks `chat-completions` to it.
#[test]
fn embedded_snapshot_exposes_hy4_flash_free() {
    let catalog = Catalog::from_snapshot(escape_llm::catalog::EMBEDDED_SNAPSHOT).unwrap();
    let model = catalog.resolve("opencode-go/hy4-flash-free").unwrap();
    assert_eq!(model.protocol, Protocol::OpenAiChat);
    assert_eq!(model.base_url, "https://opencode.ai/inference/go/openai/v1");
    assert_eq!(model.model.name, "Hy4 flash Free");
    assert!(model.model.capabilities.tools);
    assert_eq!(model.model.limit.context, 1_048_576);
    // A zero-priced model is the whole point of a free tier.
    assert_eq!(model.model.cost[0].input, 0.0);
    assert_eq!(model.model.cost[0].output, 0.0);

    // The sibling entries shipped in the same refresh stay resolvable, and the
    // Anthropic-routed one keeps its Messages protocol.
    assert!(catalog.resolve("opencode-go/hy4").is_ok());
    assert!(catalog.resolve("opencode-go/longcat-2.5-free").is_ok());
    assert_eq!(
        catalog.resolve("opencode-go/qwen4-max").unwrap().protocol,
        Protocol::AnthropicMessages
    );
}

/// The `DeepSeek` V4.1 Flash 1214 update (2026-12-14) supersedes the 1017 row on
/// every provider route it ships on, so the embedded cold-start catalog must
/// resolve it under those names with the upstream limits and wire routes —
/// not silently keep serving the stale 1017 metadata before the first fetch.
#[test]
fn embedded_snapshot_exposes_deepseek_v41_flash_1214() {
    let catalog = Catalog::from_snapshot(escape_llm::catalog::EMBEDDED_SNAPSHOT).unwrap();

    let go = catalog.resolve("opencode-go/deepseek-v4.1-flash").unwrap();
    assert_eq!(go.protocol, Protocol::OpenAiChat);
    assert_eq!(go.base_url, "https://opencode.ai/inference/go/openai/v1");
    assert_eq!(go.model.name, "DeepSeek V4.1 Flash 1214");
    assert_eq!(go.model.limit.context, 1_000_000);
    assert_eq!(go.model.limit.output, 384_000);
    assert!(go.model.capabilities.tools);
    assert_eq!(go.model.cost[0].input, 0.15);
    assert_eq!(go.model.cost[0].output, 0.6);

    let direct = catalog.resolve("deepseek/deepseek-flash").unwrap();
    assert_eq!(direct.model.name, "DeepSeek V4.1 Flash 1214");
    assert_eq!(direct.model.limit.context, 1_048_576);
    assert_eq!(direct.model.limit.output, 393_216);

    let zen = catalog.resolve("opencode/deepseek-v4.1-flash").unwrap();
    assert_eq!(zen.model.name, "DeepSeek V4.1 Flash 1214");
    assert_eq!(zen.base_url, "https://opencode.ai/inference/openai/v1");

    let router = catalog
        .resolve("openrouter/deepseek/deepseek-v4.1-flash-1214")
        .unwrap();
    assert_eq!(router.model.name, "DeepSeek V4.1 Flash 1214");
    assert_eq!(router.base_url, "https://openrouter.ai/api/v1");
}

#[test]
fn embedded_catalog_cache_returns_equal_clones() {
    let first = escape_llm::catalog::embedded_catalog().expect("first cached catalog");
    let second = Catalog::embedded_cached().expect("second cached catalog");
    assert_eq!(first.provider_count(), second.provider_count());
    assert_eq!(first.model_count(), second.model_count());
    assert_eq!(first.providers(), second.providers());
    assert_eq!(
        first.resolve("anthropic/claude-sonnet-4-5").unwrap().model,
        second.resolve("anthropic/claude-sonnet-4-5").unwrap().model
    );
    assert_eq!(
        first.resolve("openai/gpt-5").unwrap().model,
        second.resolve("openai/gpt-5").unwrap().model
    );
}

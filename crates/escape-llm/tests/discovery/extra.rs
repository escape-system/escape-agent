use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::routing::get;
use escape_llm::catalog::discovery::{
    DiscoveryApi, DiscoveryAuth, apply_discovered_models, fetch_discovery, is_plausible_discovery,
    parse_discovery_body,
};
use escape_llm::catalog::refresh::client;
use escape_llm::{Catalog, ModelInfo, Protocol};
use serde_json::json;
use zeroize::Zeroizing;

use crate::{chat_target, serve};

#[test]
fn openrouter_shape_keeps_price_and_free_suffix() {
    // Prices are USD per token, as OpenRouter publishes them.
    let body = r#"{
      "data": [
        {
          "id": "meta/muse-ember-1.1:free",
          "canonical_slug": "meta/muse-ember-1.1-20261201",
          "name": "Meta: Muse Ember 1.1 (free)",
          "created": 1795000000,
          "context_length": 1048576,
          "architecture": {
            "modality": "text+image->text",
            "input_modalities": ["text", "image"],
            "output_modalities": ["text"]
          },
          "pricing": {
            "prompt": "0.0000010",
            "completion": "0.0000020",
            "input_cache_read": "0.0000001"
          },
          "top_provider": {"max_completion_tokens": 65536},
          "supported_parameters": ["tools", "reasoning"]
        }
      ]
    }"#;
    let target = chat_target(
        "openrouter",
        DiscoveryApi::OpenRouter,
        "https://openrouter.ai/api/v1",
    );
    let models = parse_discovery_body(body, &target).expect("openrouter body parses");
    assert_eq!(models.len(), 1);
    let model = &models[0];
    assert_eq!(model.id, "meta/muse-ember-1.1:free");
    assert_eq!(
        model.canonical.as_deref(),
        Some("meta/muse-ember-1.1-20261201")
    );
    assert_eq!(model.protocol, Protocol::OpenAiChat);
    assert_eq!(model.limit.context, 1_048_576);
    assert_eq!(model.limit.output, 65_536);
    assert_eq!(model.capabilities.input, vec!["text", "image"]);
    // USD per token -> USD per 1M tokens.
    assert!((model.cost[0].input - 1.0).abs() < 1e-9);
    assert!((model.cost[0].output - 2.0).abs() < 1e-9);
    assert!((model.cost[0].cache.read - 0.1).abs() < 1e-9);
    assert!(model.capabilities.tools);
    assert!(!model.variants.is_empty(), "reasoning yields variants");
    assert_eq!(model.time.released, 1_795_000_000_000);
}

#[test]
fn auth_is_never_printed() {
    let bearer = DiscoveryAuth::Bearer(Zeroizing::new("sk-super-secret".to_owned()));
    let rendered = format!("{bearer:?}");
    assert!(!rendered.contains("sk-super-secret"));
    assert!(rendered.contains("<redacted>"));

    let header = DiscoveryAuth::Header {
        name: "x-api-key".to_owned(),
        value: Zeroizing::new("sk-header-secret".to_owned()),
    };
    let rendered = format!("{header:?}");
    assert!(!rendered.contains("sk-header-secret"));
    assert!(rendered.contains("x-api-key"));

    let query = DiscoveryAuth::Query {
        name: "key".to_owned(),
        value: Zeroizing::new("sk-query-secret".to_owned()),
    };
    let rendered = format!("{query:?}");
    assert!(!rendered.contains("sk-query-secret"));

    // The whole target must be debug-printable without leaking either.
    let target = chat_target("p", DiscoveryApi::Gemini, "https://example.invalid").with_auth(query);
    let rendered = format!("{target:?}");
    assert!(!rendered.contains("sk-query-secret"));
}

#[test]
fn discovery_plausibility_needs_at_least_one_model() {
    assert!(!is_plausible_discovery(0));
    assert!(is_plausible_discovery(1));
}

#[test]
fn a_bare_row_without_a_package_stays_unsupported() {
    // No package means no route to synthesize: inventing a protocol would be a
    // wrong wire call, so the model is returned but cannot be resolved.
    let target = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        "http://127.0.0.1:1234/v1",
    );
    let models = parse_discovery_body(r#"{"data":[{"id":"local-model"}]}"#, &target)
        .expect("bare body parses");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].protocol, Protocol::Unsupported);
    assert!(models[0].package.is_none());
    assert!(models[0].settings.is_none());
}

#[test]
fn discovery_never_prunes_or_touches_another_provider() {
    let mut catalog = Catalog::default();
    catalog.upsert_provider_models(vec![
        ModelInfo::default_for("local", "withdrawn-from-the-list"),
        ModelInfo::default_for("other", "untouched"),
    ]);
    let target = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        "http://unused.invalid",
    )
    .with_package("@ai-sdk/openai-compatible");
    let models = parse_discovery_body(r#"{"data":[{"id":"fresh"}]}"#, &target).expect("parse");
    let applied = apply_discovered_models(&mut catalog, "local", models);
    assert_eq!(applied.added, 1);
    assert_eq!(applied.skipped_existing, 0);

    // Discovery is additive: an id the answer did not mention survives.
    assert!(catalog.model("local", "withdrawn-from-the-list").is_some());
    assert!(catalog.model("other", "untouched").is_some());
}

#[tokio::test]
async fn anthropic_pagination_reads_every_page() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let router = Router::new().route(
        "/v1/models",
        get(move |Query(query): Query<std::collections::HashMap<String, String>>| {
            let seen = Arc::clone(&seen);
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                let body = match query.get("after_id").map(String::as_str) {
                    None => json!({
                        "data": [{"id": "claude-a", "display_name": "Claude A", "type": "model"}],
                        "has_more": true,
                        "last_id": "claude-a"
                    }),
                    Some("claude-a") => json!({
                        "data": [{"id": "claude-b", "display_name": "Claude B", "type": "model"}],
                        "has_more": false,
                        "last_id": "claude-b"
                    }),
                    Some(_) => json!({"data": [], "has_more": false}),
                };
                (StatusCode::OK, [("content-type", "application/json")], body.to_string())
            }
        }),
    );
    let (origin, server) = serve(router).await;
    let target = chat_target("anthropic", DiscoveryApi::Anthropic, &origin).with_auth(
        DiscoveryAuth::Header {
            name: "x-api-key".to_owned(),
            value: Zeroizing::new("sk-test".to_owned()),
        },
    );

    let discovered = fetch_discovery(&client(), &target)
        .await
        .expect("paginated anthropic list is fetched");
    server.abort();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let ids: Vec<&str> = discovered
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    assert_eq!(ids, vec!["claude-a", "claude-b"]);

    // The cached body re-parses to the same models without the network.
    let reparsed = parse_discovery_body(&discovered.raw_body, &target).expect("cache re-parses");
    assert_eq!(reparsed.len(), 2);
}

#[tokio::test]
async fn gemini_query_auth_is_sent_and_not_logged() {
    let router = Router::new().route(
        "/v1beta/models",
        get(|Query(query): Query<std::collections::HashMap<String, String>>| async move {
            if query.get("key").map(String::as_str) != Some("sk-gemini") {
                return (
                    StatusCode::UNAUTHORIZED,
                    [("content-type", "application/json")],
                    r#"{"error":"no key"}"#.to_owned(),
                );
            }
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                r#"{"models":[{"name":"models/gemini-4-neon","supportedGenerationMethods":["generateContent"]}]}"#.to_owned(),
            )
        }),
    );
    let (origin, server) = serve(router).await;
    let target = chat_target("google", DiscoveryApi::Gemini, &format!("{origin}/v1beta"))
        .with_auth(DiscoveryAuth::Query {
            name: "key".to_owned(),
            value: Zeroizing::new("sk-gemini".to_owned()),
        });

    let discovered = fetch_discovery(&client(), &target)
        .await
        .expect("gemini query auth is accepted");
    server.abort();
    assert_eq!(discovered.models.len(), 1);
    assert_eq!(discovered.models[0].id, "gemini-4-neon");

    // A rejected credential produces an error whose text names the provider and
    // the path but never the query value.
    let router = Router::new().route(
        "/v1beta/models",
        get(|| async { (StatusCode::UNAUTHORIZED, "nope") }),
    );
    let (origin, server) = serve(router).await;
    let rejected = chat_target("google", DiscoveryApi::Gemini, &format!("{origin}/v1beta"))
        .with_auth(DiscoveryAuth::Query {
            name: "key".to_owned(),
            value: Zeroizing::new("sk-gemini".to_owned()),
        });
    let error = fetch_discovery(&client(), &rejected)
        .await
        .expect_err("401 is an error");
    server.abort();
    assert!(!error.to_string().contains("sk-gemini"), "{error}");
    assert!(error.to_string().contains("google"), "{error}");
}

#[test]
fn malibu_style_openai_compatible_metadata_and_availability() {
    let body = json!({
        "object": "list",
        "data": [
            {
                "id": "offline-model",
                "available": false,
                "routed": true,
                "capabilities": {
                    "max_context_tokens": 512_000,
                    "max_output_tokens": 64_000,
                    "tools": true,
                    "vision": true
                }
            },
            {
                "id": "deepseek-v4-custom",
                "name": "DeepSeek V4 Custom",
                "available": true,
                "routed": true,
                "capabilities": {
                    "max_context_tokens": 1_048_576,
                    "max_output_tokens": 131_072,
                    "tools": false,
                    "vision": false,
                    "reasoning_field": "  reasoning_content  ",
                    "supported_reasoning_efforts": ["default", "", "low", "max", "low"]
                }
            },
            {
                "id": "fallback-meta",
                "context_length": 262_144,
                "max_output_tokens": 16_384,
                "capabilities": {
                    "max_context_tokens": 0,
                    "max_output_tokens": 0,
                    "tools": true,
                    "vision": true,
                    "reasoning_field": "   ",
                    "supported_reasoning_efforts": ["default", ""]
                }
            },
            {
                "id": "deepseek-v4-heuristic",
                "capabilities": {
                    "context_length": 300_000,
                    "supported_reasoning_efforts": []
                }
            }
        ]
    });

    let target = chat_target(
        "malibu",
        DiscoveryApi::OpenAiCompatible,
        "https://api.malibu.tech/v1",
    )
    .with_package("@ai-sdk/openai-compatible");
    let models = parse_discovery_body(&body.to_string(), &target).expect("malibu body parses");

    // `available: false` row is dropped; boolean `routed: true` does not confuse `routed_ids`.
    assert_eq!(models.len(), 3);
    assert!(models.iter().all(|m| m.id != "offline-model"));

    let custom = models
        .iter()
        .find(|m| m.id == "deepseek-v4-custom")
        .expect("deepseek-v4-custom");
    assert_eq!(custom.protocol, Protocol::OpenAiChat);
    assert_eq!(custom.limit.context, 1_048_576);
    assert_eq!(custom.limit.output, 131_072);
    assert!(!custom.capabilities.tools, "explicit tools:false preserved");
    assert_eq!(custom.capabilities.input, vec!["text"]);
    assert_eq!(
        custom
            .compatibility
            .as_deref()
            .and_then(|c| c.reasoning_field.as_deref()),
        Some("reasoning_content")
    );
    let custom_variants: Vec<&str> = custom.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(custom_variants, vec!["low", "max"]);

    let fallback = models
        .iter()
        .find(|m| m.id == "fallback-meta")
        .expect("fallback-meta");
    assert_eq!(fallback.limit.context, 262_144);
    assert_eq!(fallback.limit.output, 16_384);
    assert!(fallback.capabilities.tools);
    assert_eq!(fallback.capabilities.input, vec!["text", "image"]);
    assert!(fallback.compatibility.is_none());
    assert!(fallback.variants.is_empty());

    // Empty `supported_reasoning_efforts` falls back to keyword heuristic inference.
    let heuristic = models
        .iter()
        .find(|m| m.id == "deepseek-v4-heuristic")
        .expect("deepseek-v4-heuristic");
    assert_eq!(heuristic.limit.context, 300_000);
    assert_eq!(heuristic.limit.output, 32_000);
    let heuristic_variants: Vec<&str> = heuristic.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(heuristic_variants, vec!["low", "high", "max"]);
}

#[test]
fn malibu_style_metadata_without_package_preserves_fields_and_skips_variants() {
    let body = json!({
        "data": [{
            "id": "deepseek-v4-raw",
            "capabilities": {
                "max_context_tokens": 100_000,
                "max_output_tokens": 10_000,
                "tools": false,
                "vision": false,
                "reasoning_field": "reasoning_content",
                "supported_reasoning_efforts": ["low", "high"]
            }
        }]
    });
    let target = chat_target(
        "malibu",
        DiscoveryApi::OpenAiCompatible,
        "https://api.malibu.tech/v1",
    );
    let models = parse_discovery_body(&body.to_string(), &target).expect("parses");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].protocol, Protocol::Unsupported);
    assert_eq!(models[0].limit.context, 100_000);
    assert_eq!(models[0].limit.output, 10_000);
    assert!(!models[0].capabilities.tools);
    assert_eq!(models[0].capabilities.input, vec!["text"]);
    assert_eq!(
        models[0]
            .compatibility
            .as_deref()
            .and_then(|c| c.reasoning_field.as_deref()),
        Some("reasoning_content")
    );
    assert!(models[0].variants.is_empty());
}

#[test]
fn malibu_all_unavailable_rows_returns_error() {
    let body = json!({
        "data": [
            {"id": "off-1", "available": false},
            {"id": "off-2", "available": false}
        ]
    });
    let target = chat_target(
        "malibu",
        DiscoveryApi::OpenAiCompatible,
        "https://api.malibu.tech/v1",
    )
    .with_package("@ai-sdk/openai-compatible");
    let err =
        parse_discovery_body(&body.to_string(), &target).expect_err("no available rows must fail");
    assert!(err.to_string().contains("no usable ids"), "{err}");
}

#[test]
fn opendesign_style_metadata_and_architecture_parsing() {
    let body = json!({
        "object": "list",
        "data": [
            {
                "id": "deepseek-v4.1-flash-1214",
                "created": 1_797_206_400,
                "owned_by": "opendesign",
                "architecture": {
                    "input_modalities": ["text", "image", "file"],
                    "output_modalities": ["text"]
                },
                "metadata": {
                    "context_limit": 1_050_000,
                    "context_budget": 900_000,
                    "max_output_tokens": 65_536,
                    "capability": {
                        "tools": true,
                        "reasoning_field": "reasoning_content",
                        "supported_reasoning_efforts": ["low", "medium", "high"]
                    }
                }
            },
            {
                "id": "budget-only-model",
                "metadata": {
                    "context_budget": 200_000,
                    "output_limit": 32_768,
                    "capability": ["tool_calling", "vision"]
                }
            }
        ]
    });

    let target = chat_target(
        "opendesign",
        DiscoveryApi::OpenAiCompatible,
        "https://amr-link.open-design.ai/v1",
    )
    .with_package("@ai-sdk/openai-compatible");
    let models = parse_discovery_body(&body.to_string(), &target).expect("opendesign body parses");
    assert_eq!(models.len(), 2);

    let flash = models
        .iter()
        .find(|m| m.id == "deepseek-v4.1-flash-1214")
        .expect("flash");
    assert_eq!(flash.protocol, Protocol::OpenAiChat);
    assert_eq!(flash.limit.context, 1_050_000);
    assert_eq!(flash.limit.output, 65_536);
    assert!(flash.capabilities.tools);
    assert_eq!(flash.capabilities.input, vec!["text", "image", "pdf"]);
    assert_eq!(flash.capabilities.output, vec!["text"]);
    assert_eq!(
        flash
            .compatibility
            .as_deref()
            .and_then(|c| c.reasoning_field.as_deref()),
        Some("reasoning_content")
    );
    let efforts: Vec<&str> = flash.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(efforts, vec!["low", "medium", "high"]);

    let budget = models
        .iter()
        .find(|m| m.id == "budget-only-model")
        .expect("budget");
    assert_eq!(budget.limit.context, 200_000);
    assert_eq!(budget.limit.output, 32_768);
    assert!(budget.capabilities.tools);
    assert_eq!(budget.capabilities.input, vec!["text", "image"]);
}

#[test]
fn discovery_accepts_model_reasoning_coding_and_filters_non_chat_rows() {
    let body = json!({
        "object": "list",
        "data": [
            { "id": "k3.2-flash", "type": "reasoning" },
            { "id": "coder-pro", "type": "coding" },
            { "id": "claude-sonnet-5", "type": "model" },
            { "id": "text-embedding-3-large", "type": "model" },
            { "id": "whisper-large-v3", "type": "model" },
            { "id": "rerank-v3", "type": "model" },
            {
                "id": "bge-m3",
                "type": "model",
                "architecture": { "modality": "text->embeddings" }
            },
            {
                "id": "voice-synth",
                "type": "model",
                "architecture": { "output_modalities": ["audio"] }
            },
            { "id": "explicit-embed", "type": "embedding" },
            { "id": "explicit-audio", "type": "audio" },
            { "id": "explicit-rerank", "type": "rerank" }
        ]
    });
    let target = chat_target(
        "opendesign",
        DiscoveryApi::OpenAiCompatible,
        "https://amr-link.open-design.ai/v1",
    )
    .with_package("@ai-sdk/openai-compatible");
    let models = parse_discovery_body(&body.to_string(), &target).expect("mixed list parses");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["claude-sonnet-5", "coder-pro", "k3.2-flash"]);
}

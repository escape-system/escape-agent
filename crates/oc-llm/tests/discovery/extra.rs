use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use oc_llm::catalog::discovery::{
    DiscoveryApi, DiscoveryAuth, apply_discovered_models, fetch_discovery, is_plausible_discovery,
    parse_discovery_body,
};
use oc_llm::catalog::refresh::client;
use oc_llm::{Catalog, ModelInfo, Protocol};
use serde_json::json;
use zeroize::Zeroizing;

use crate::{BARE_LIST, chat_target, serve};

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

#[tokio::test]
async fn anthropic_bearer_and_default_version_header_are_sent() {
    let router = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            let key_ok = headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
                == Some("sk-anthropic");
            let version_ok = headers
                .get("anthropic-version")
                .and_then(|value| value.to_str().ok())
                == Some("2023-06-01");
            if !key_ok || !version_ok {
                return (StatusCode::UNAUTHORIZED, "missing anthropic headers").into_response();
            }
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                r#"{"data":[{"id":"claude-x","type":"model"}],"has_more":false}"#,
            )
                .into_response()
        }),
    );
    let (origin, server) = serve(router).await;
    let target = chat_target("anthropic", DiscoveryApi::Anthropic, &origin).with_auth(
        DiscoveryAuth::Header {
            name: "x-api-key".to_owned(),
            value: Zeroizing::new("sk-anthropic".to_owned()),
        },
    );
    let discovered = fetch_discovery(&client(), &target)
        .await
        .expect("default anthropic-version is attached");
    server.abort();
    assert_eq!(discovered.models.len(), 1);
}

#[tokio::test]
async fn a_failed_fetch_leaves_the_catalog_unchanged() {
    let router = Router::new().route(
        "/v1/models",
        get(|| async { (StatusCode::SERVICE_UNAVAILABLE, "down") }),
    );
    let (origin, server) = serve(router).await;
    let mut catalog = Catalog::default();
    catalog.upsert_provider_models(vec![ModelInfo::default_for("local", "kept")]);
    let before = catalog.models();

    let target = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/v1"),
    );
    if let Ok(discovered) = fetch_discovery(&client(), &target).await {
        apply_discovered_models(&mut catalog, "local", discovered.models);
    }
    server.abort();

    assert_eq!(catalog.models(), before);
}

#[tokio::test]
async fn a_models_alias_with_a_trailing_slash_is_not_double_joined() {
    let router = Router::new().route(
        "/v1/models",
        get(|| async {
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                BARE_LIST,
            )
        }),
    );
    let (origin, server) = serve(router).await;
    let target = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/v1/"),
    )
    .with_package("@ai-sdk/openai-compatible");
    let discovered = fetch_discovery(&client(), &target)
        .await
        .expect("trailing slash is trimmed");
    server.abort();
    assert_eq!(discovered.models.len(), 1);
}

#[tokio::test]
async fn bearer_auth_is_sent_to_an_openai_compatible_endpoint() {
    let router = Router::new().route(
        "/v1/models",
        get(|headers: HeaderMap| async move {
            let authorized = headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                == Some("Bearer sk-openai");
            if !authorized {
                return (StatusCode::UNAUTHORIZED, "no bearer token").into_response();
            }
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                BARE_LIST,
            )
                .into_response()
        }),
    );
    let (origin, server) = serve(router).await;
    let target = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/v1"),
    )
    .with_auth(DiscoveryAuth::Bearer(Zeroizing::new(
        "sk-openai".to_owned(),
    )))
    .with_package("@ai-sdk/openai-compatible");
    let discovered = fetch_discovery(&client(), &target)
        .await
        .expect("bearer auth is accepted");
    server.abort();
    assert_eq!(discovered.models.len(), 1);
}

#[tokio::test]
async fn an_invalid_header_name_is_a_configuration_error() {
    let target = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        "http://127.0.0.1:9/v1",
    )
    .with_header("bad header", "value");
    let error = fetch_discovery(&client(), &target)
        .await
        .expect_err("an invalid header name is rejected before the request");
    assert!(matches!(error, oc_llm::LlmError::Config { .. }), "{error}");
}

#[test]
fn discovered_reasoning_models_synthesize_thinking_variants_automatically() {
    let anthropic = parse_discovery_body(
        r#"{"data":[
            {"id":"claude-sonnet-4-6","display_name":"Claude Sonnet 4.6","type":"model"},
            {"id":"claude-3-7-sonnet-20250219","display_name":"Claude 3.7 Sonnet","type":"model"},
            {"id":"claude-3-haiku-20240307","display_name":"Claude 3 Haiku","type":"model"}
        ]}"#,
        &chat_target(
            "anthropic",
            DiscoveryApi::Anthropic,
            "https://api.anthropic.com",
        )
        .with_package("@ai-sdk/anthropic"),
    )
    .expect("anthropic parses");
    assert!(
        anthropic[0].variants.iter().any(|v| v.id == "high"),
        "sonnet 4.6 synthesizes effort variants: {:?}",
        anthropic[0].variants
    );
    assert!(
        !anthropic[1].variants.is_empty(),
        "claude 3.7 synthesizes budget variants"
    );
    assert!(
        anthropic[2].variants.is_empty(),
        "non-reasoning claude 3 haiku stays empty"
    );

    let gemini = parse_discovery_body(
        r#"{"models":[
            {"name":"models/gemini-2.5-pro","outputTokenLimit":65536,"supportedGenerationMethods":["generateContent"]},
            {"name":"models/gemini-4-neon","outputTokenLimit":131072,"supportedGenerationMethods":["generateContent"]}
        ]}"#,
        &chat_target(
            "google",
            DiscoveryApi::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
        )
        .with_package("@ai-sdk/google"),
    )
    .expect("gemini parses");
    assert!(
        !gemini[0].variants.is_empty(),
        "gemini 2.5 pro synthesizes thinking budget"
    );
    assert!(
        gemini[1].variants.iter().any(|v| v.id == "high"),
        "gemini 4 neon synthesizes effort variants"
    );

    let openai = parse_discovery_body(
        r#"{"data":[{"id":"gpt-5"},{"id":"gpt-4o-mini"}]}"#,
        &chat_target(
            "openai",
            DiscoveryApi::OpenAiCompatible,
            "https://api.openai.com/v1",
        )
        .with_package("@ai-sdk/openai"),
    )
    .expect("openai parses");
    let gpt5 = openai
        .iter()
        .find(|m| m.id == "gpt-5")
        .expect("gpt-5 present");
    let gpt4o_mini = openai
        .iter()
        .find(|m| m.id == "gpt-4o-mini")
        .expect("gpt-4o-mini present");
    assert!(gpt5.variants.iter().any(|v| v.id == "xhigh"));
    assert!(gpt4o_mini.variants.is_empty());
}

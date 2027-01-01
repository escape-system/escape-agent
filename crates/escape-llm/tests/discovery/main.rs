//! Provider-independent automatic model discovery.
//!
//! Every test is offline and deterministic: upstreams are local axum servers and
//! caches live in `tempfile` directories.

mod auth_and_variants;
mod extra;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use escape_llm::catalog::discovery::{
    DEFAULT_ANTHROPIC_PACKAGE, DEFAULT_GEMINI_PACKAGE, DiscoveryApi, DiscoveryTarget,
    apply_discovered_models, discovery_cache_path, fetch_discovery, parse_discovery_body,
};
use escape_llm::catalog::refresh::{client, read_cache, write_cache};
use escape_llm::{Catalog, ModelInfo, Protocol};
use tempfile::TempDir;

/// Start `router` on an ephemeral loopback port and return its origin.
pub(crate) async fn serve(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{address}"), server)
}

pub(crate) fn chat_target(provider_id: &str, api: DiscoveryApi, base_url: &str) -> DiscoveryTarget {
    DiscoveryTarget::new(provider_id, api, base_url)
}

pub(crate) const BARE_LIST: &str = r#"{
  "object": "list",
  "data": [
    {"id": "meta/muse-ember-1.1:free", "name": "Muse Ember 1.1 (free)"}
  ]
}"#;

#[tokio::test]
async fn openai_compatible_bare_list_adds_a_model_the_bundled_catalog_lacks() {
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
        "openrouter",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/v1"),
    )
    .with_package("@ai-sdk/openai-compatible");

    let discovered = fetch_discovery(&client(), &target)
        .await
        .expect("bare OpenAI-compatible list is fetched");
    server.abort();

    assert_eq!(discovered.models.len(), 1);
    let mut catalog = Catalog::default();
    catalog.upsert_provider(escape_llm::ProviderInfo {
        id: "openrouter".to_owned(),
        canonical: None,
        name: "OpenRouter".to_owned(),
        activation: escape_llm::Activation::Auto,
        package: "@ai-sdk/openai-compatible".to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: Vec::new(),
    });
    let applied = apply_discovered_models(&mut catalog, "openrouter", discovered.models);
    assert_eq!(applied.added, 1);
    assert_eq!(applied.skipped_existing, 0);

    let model = catalog
        .model("openrouter", "meta/muse-ember-1.1:free")
        .expect("discovered model is in the catalog");
    // The id is carried verbatim, `:free` suffix included.
    assert_eq!(model.id, "meta/muse-ember-1.1:free");
    assert_eq!(model.name, "Muse Ember 1.1 (free)");
    assert_eq!(model.protocol, Protocol::OpenAiChat);
    assert_eq!(
        model
            .settings
            .as_ref()
            .and_then(|settings| settings.get("baseURL"))
            .and_then(serde_json::Value::as_str),
        Some(format!("{origin}/v1").as_str())
    );
    // A bare row has no published limits, so the catalog defaults apply.
    assert_eq!(model.limit.context, 200_000);
    assert_eq!(model.limit.output, 32_000);
    assert!(model.capabilities.tools);

    // The discovered model resolves through the provider the caller configured.
    let resolved = catalog
        .resolve("openrouter/meta/muse-ember-1.1:free")
        .expect("discovered model resolves");
    assert_eq!(resolved.protocol, Protocol::OpenAiChat);
    assert_eq!(resolved.base_url, format!("{origin}/v1"));
}

#[tokio::test]
async fn free_variant_is_a_separate_model() {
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
        "openrouter",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/v1"),
    )
    .with_package("@ai-sdk/openai-compatible");

    let discovered = fetch_discovery(&client(), &target).await.expect("fetch");
    server.abort();

    let mut catalog = Catalog::default();
    let paid = ModelInfo::default_for("openrouter", "meta/muse-ember");
    catalog.upsert_provider_models(vec![paid]);

    let applied = apply_discovered_models(&mut catalog, "openrouter", discovered.models);
    assert_eq!(applied.added, 1, "the paid variant was not overwritten");
    assert_eq!(applied.skipped_existing, 0);

    // Both entries coexist: a `:free` suffix is part of the id, not a variant.
    assert!(
        catalog
            .model("openrouter", "meta/muse-ember-1.1:free")
            .is_some()
    );
    assert!(catalog.model("openrouter", "meta/muse-ember").is_some());
}

#[tokio::test]
async fn existing_ids_are_never_downgraded() {
    // The feed entry carries a route, a price band and a variant; the discovered
    // row is bare. Applying discovery must leave the rich entry alone.
    let rich = ModelInfo {
        id: escape_llm::SharedStr::intern("p/m"),
        model_id: escape_llm::SharedStr::intern("p/m"),
        provider_id: escape_llm::SharedStr::intern("p"),
        canonical: Some(escape_llm::SharedStr::intern("p/canonical")),
        kind: Some(escape_llm::SharedStr::intern("chat")),
        name: escape_llm::SharedStr::intern("Rich Model"),
        family: None,
        compatibility: None,
        package: Some(escape_llm::SharedStr::intern("@ai-sdk/anthropic")),
        settings: None,
        headers: None,
        body: None,
        capabilities: std::sync::Arc::new(escape_llm::Capabilities::default()),
        variants: std::sync::Arc::new(vec![escape_llm::Variant {
            id: escape_llm::SharedStr::intern("high"),
            settings: None,
            headers: None,
            body: None,
        }]),
        time: escape_llm::ModelTime::default(),
        cost: std::sync::Arc::new(vec![escape_llm::Cost {
            input: 3.0,
            output: 15.0,
            ..escape_llm::Cost::default()
        }]),
        status: escape_llm::ModelStatus::Active,
        enabled: true,
        limit: escape_llm::Limit::default(),
        protocol: Protocol::AnthropicMessages,
    };
    let mut catalog = Catalog::default();
    catalog.upsert_provider_models(vec![rich.clone()]);

    let discovered_target =
        chat_target("p", DiscoveryApi::OpenAiCompatible, "http://unused.invalid");
    let bare = parse_discovery_body(r#"{"data":[{"id":"p/m"}]}"#, &discovered_target)
        .expect("bare body parses");
    assert_eq!(bare[0].protocol, Protocol::Unsupported);

    let applied = apply_discovered_models(&mut catalog, "p", bare);
    assert_eq!(applied.added, 0);
    assert_eq!(applied.skipped_existing, 1);

    let kept = catalog.model("p", "p/m").expect("existing model remains");
    assert_eq!(kept, &rich, "the rich catalog entry is untouched");
    assert_eq!(kept.cost[0].input, 3.0);
    assert_eq!(kept.variants.len(), 1);
    assert_eq!(kept.canonical.as_deref(), Some("p/canonical"));
}

#[test]
fn cache_round_trip_is_atomic_and_missing_is_none() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("models-cache.json");
    assert!(read_cache(&path).is_none());
    write_cache(&path, BARE_LIST).expect("write cache");
    assert_eq!(
        read_cache(&path).expect("cache exists").expect("readable"),
        BARE_LIST
    );
    // `write_cache` renames its temp file into place, so none is left behind.
    assert!(!path.with_extension("json.tmp").exists());
}

#[test]
fn discovery_cache_path_sanitizes_the_provider_id() {
    let plain = discovery_cache_path("zai-coding-plan");
    assert_eq!(
        plain.file_name().and_then(|name| name.to_str()),
        Some("zai-coding-plan-models-cache.json")
    );
    let slash = discovery_cache_path("a/b");
    assert_eq!(
        slash.file_name().and_then(|name| name.to_str()),
        Some("a-b-models-cache.json")
    );
    // The sanitized name never leaves the data directory.
    assert!(!slash.to_string_lossy().contains("a/b"));
    assert_eq!(
        discovery_cache_path("")
            .file_name()
            .and_then(|name| name.to_str()),
        Some("provider-models-cache.json")
    );
}

#[tokio::test]
async fn a_truncated_or_empty_body_is_rejected() {
    let router = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                (
                    StatusCode::OK,
                    [("content-type", "application/json")],
                    r#"{"data":[]}"#,
                )
            }),
        )
        .route(
            "/broken/models",
            get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "upstream exploded") }),
        );
    let (origin, server) = serve(router).await;
    let mut catalog = Catalog::default();
    catalog.upsert_provider_models(vec![ModelInfo::default_for("local", "kept")]);

    let empty = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/v1"),
    );
    let error = fetch_discovery(&client(), &empty)
        .await
        .expect_err("an empty list is not a discovery result");
    assert!(error.to_string().contains("provider model list"), "{error}");

    let broken = chat_target(
        "local",
        DiscoveryApi::OpenAiCompatible,
        &format!("{origin}/broken"),
    );
    let error = fetch_discovery(&client(), &broken)
        .await
        .expect_err("a 500 is not a discovery result");
    assert_eq!(error.retry_after_ms(), None);

    // The contract callers rely on: when `fetch_discovery` fails, no apply runs,
    // so the catalog is exactly what it was.
    assert_eq!(catalog.models().len(), 1);
    assert!(catalog.model("local", "kept").is_some());
    server.abort();
}

#[test]
fn anthropic_and_gemini_shapes_parse() {
    let anthropic_target = chat_target(
        "anthropic",
        DiscoveryApi::Anthropic,
        "https://api.anthropic.com",
    );
    let anthropic = parse_discovery_body(
        r#"{"data":[{"id":"claude-x","display_name":"Claude X","created_at":"2026-01-02T00:00:00Z","type":"model"},
                    {"id":"not-a-model","type":"other"}],"has_more":false}"#,
        &anthropic_target,
    )
    .expect("anthropic body parses");
    assert_eq!(anthropic.len(), 1, "`type != model` rows are skipped");
    assert_eq!(anthropic[0].id, "claude-x");
    assert_eq!(anthropic[0].name, "Claude X");
    assert_eq!(anthropic[0].protocol, Protocol::AnthropicMessages);
    assert_eq!(
        anthropic[0].package.as_deref(),
        Some(DEFAULT_ANTHROPIC_PACKAGE)
    );
    assert_eq!(
        anthropic[0]
            .settings
            .as_ref()
            .and_then(|settings| settings.get("baseURL"))
            .and_then(serde_json::Value::as_str),
        Some("https://api.anthropic.com/v1")
    );

    let gemini_target = chat_target(
        "google",
        DiscoveryApi::Gemini,
        "https://generativelanguage.googleapis.com/v1beta",
    );
    let gemini = parse_discovery_body(
        r#"{"models":[
             {"name":"models/gemini-4-neon","displayName":"Gemini 4 Neon",
              "inputTokenLimit":1048576,"outputTokenLimit":65536,
              "supportedGenerationMethods":["generateContent"]},
             {"name":"models/embed-x","supportedGenerationMethods":["embedContent"]}
           ]}"#,
        &gemini_target,
    )
    .expect("gemini body parses");
    assert_eq!(gemini.len(), 1);
    assert_eq!(gemini[0].id, "gemini-4-neon");
    assert_eq!(gemini[0].name, "Gemini 4 Neon");
    assert_eq!(gemini[0].protocol, Protocol::Gemini);
    assert_eq!(gemini[0].package.as_deref(), Some(DEFAULT_GEMINI_PACKAGE));
    assert_eq!(gemini[0].limit.context, 1_048_576);
    assert_eq!(gemini[0].limit.output, 65_536);
}

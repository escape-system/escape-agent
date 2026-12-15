use super::super::{Catalog, Protocol};
use super::tests::LIVE;
use super::*;

#[test]
fn a_truncated_provider_model_list_is_rejected() {
    assert!(parse_provider_models("{}", "opencode-go").is_err());
    assert!(parse_provider_models(r#"{"data":[]}"#, "opencode-go").is_err());
    assert!(parse_provider_models("not json", "opencode-go").is_err());
    assert!(parse_provider_models(r#"{"data":[{"id":"route-less"}]}"#, "opencode-go").is_err());
}

#[tokio::test]
async fn refresh_now_fetches_caches_and_applies_once() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join(CACHE_FILE);
    let router = axum::Router::new().route("/live", axum::routing::get(|| async { LIVE }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/live", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = std::sync::Arc::clone(&calls);
    refresh_now(&client(), &url, &cache, |body| {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(body, LIVE);
        Ok(())
    })
    .await
    .unwrap();
    server.abort();

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(read_cache(&cache).unwrap().unwrap(), LIVE);
}

#[tokio::test]
async fn conditional_fetch_returns_304_when_the_cached_etag_matches() {
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::{IntoResponse, Response};

    async fn live(headers: HeaderMap) -> Response {
        if headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            == Some("\"v1\"")
        {
            return StatusCode::NOT_MODIFIED.into_response();
        }
        (StatusCode::OK, [(header::ETAG, "\"v1\"")], LIVE).into_response()
    }

    let router = axum::Router::new().route("/live", axum::routing::get(live));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/live", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());

    let first = fetch_live_conditional(&client(), &url, None).await.unwrap();
    assert_eq!(
        first,
        LiveFetch::Modified {
            body: LIVE.to_owned(),
            etag: Some("\"v1\"".to_owned()),
        }
    );

    let second = fetch_live_conditional(&client(), &url, Some("\"v1\""))
        .await
        .unwrap();
    assert_eq!(second, LiveFetch::NotModified);

    let stale = fetch_live_conditional(&client(), &url, Some("\"v0\""))
        .await
        .unwrap();
    assert!(matches!(stale, LiveFetch::Modified { .. }));
    server.abort();
}

#[test]
fn cache_etag_round_trips_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join(CACHE_FILE);
    assert_eq!(read_cache_etag(&cache), None);
    write_cache_etag(&cache, Some("\"v1\"")).unwrap();
    assert_eq!(read_cache_etag(&cache), Some("\"v1\"".to_owned()));
    write_cache_etag(&cache, None).unwrap();
    assert_eq!(read_cache_etag(&cache), None);
    assert!(!cache_etag_path(&cache).exists());
}

const GO_MODELS: &str = r#"{
  "object": "list",
  "data": [
    {
      "id": "hy4-flash-free", "type": "chat", "name": "Hy4 flash Free",
      "canonical_id": "tencent/hy4-flash", "release_date": "2026-11-16",
      "modalities": {"input": ["text", "image/png"], "output": ["text"]},
      "capabilities": {"tools": {"supported": true}},
      "limit": {"context": 1048576, "output": 65536},
      "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}},
      "api": {"chat-completions": {
        "base_url": "https://opencode.ai/inference/go/openai/v1",
        "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
      }}
    },
    {
      "id": "another-go-model", "type": "chat", "name": "Another",
      "api": {"chat-completions": {
        "base_url": "https://opencode.ai/inference/go/openai/v1",
        "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
      }}
    }
  ]
}"#;

#[tokio::test]
async fn fetch_opencode_go_models_fetches_and_parses_with_an_explicit_url() {
    let router =
        axum::Router::new().route("/go/v1/models", axum::routing::get(|| async { GO_MODELS }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/go/v1/models", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());

    let models = fetch_opencode_go_models(&client(), &url).await.unwrap();
    server.abort();

    assert_eq!(models.len(), 2);
    let hy4 = models
        .iter()
        .find(|model| model.id == "hy4-flash-free")
        .expect("hy4-flash-free is published");
    assert_eq!(hy4.provider_id, "opencode-go");
    assert_eq!(hy4.canonical.as_deref(), Some("tencent/hy4-flash"));
    assert_eq!(hy4.limit.context, 1_048_576);
}

#[tokio::test]
async fn fetch_opencode_go_models_rejects_a_bad_response() {
    let router = axum::Router::new().route(
        "/bad",
        axum::routing::get(|| async { (axum::http::StatusCode::BAD_GATEWAY, "bad") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/bad", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());

    let result = fetch_opencode_go_models(&client(), &url).await;
    server.abort();

    assert!(result.is_err());
}

#[tokio::test]
async fn refresh_now_never_applies_a_failed_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join(CACHE_FILE);
    let router = axum::Router::new().route(
        "/bad",
        axum::routing::get(|| async { (axum::http::StatusCode::BAD_REQUEST, "bad") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/bad", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, router).into_future());

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = std::sync::Arc::clone(&calls);
    let result = refresh_now(&client(), &url, &cache, |_| {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    })
    .await;
    server.abort();

    assert!(result.is_err());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(read_cache(&cache).is_none());
}

const NOUS_MODELS: &str = r#"{
  "data": [
    {
      "id": "google/gemini-4-hydrogen",
      "canonical_slug": "google/gemini-4-hydrogen-202611",
      "name": "Google: Gemini 4 Hydrogen",
      "created": 1795000000,
      "context_length": 1048576,
      "architecture": {
        "modality": "text+image+file->text",
        "input_modalities": ["text", "image", "file"],
        "output_modalities": ["text"]
      },
      "pricing": {
        "prompt": "0.0000015000",
        "completion": "0.0000075000",
        "input_cache_read": "0.0000000750",
        "input_cache_write": "0.0000000833"
      },
      "top_provider": {"context_length": 1048576, "max_completion_tokens": 943718},
      "supported_parameters": ["reasoning", "reasoning_effort", "tools", "tool_choice"]
    },
    {
      "id": "qwen/qwen4-max:free",
      "name": "Qwen: Qwen4 Max (free)",
      "context_length": 1000000,
      "pricing": {"prompt": "0", "completion": "0"},
      "supported_parameters": ["tools"]
    },
    {
      "id": "perplexity/pplx-embed-v2-context-0.6b",
      "name": "Embed",
      "context_length": 32000,
      "architecture": {"modality": "text->embeddings"},
      "supported_parameters": []
    }
  ]
}"#;

#[test]
fn parse_nous_models_converts_pricing_modalities_and_reasoning() {
    let models = parse_nous_models(NOUS_MODELS).unwrap();
    assert_eq!(models.len(), 3);

    let gemini = &models[0];
    assert_eq!(gemini.provider_id, "nous");
    assert_eq!(gemini.id, "google/gemini-4-hydrogen");
    assert_eq!(gemini.model_id, "google/gemini-4-hydrogen");
    assert_eq!(gemini.kind.as_deref(), Some("chat"));
    assert_eq!(gemini.protocol, Protocol::OpenAiChat);
    assert_eq!(gemini.limit.context, 1_048_576);
    assert_eq!(gemini.limit.output, 943_718);
    assert_eq!(gemini.capabilities.input, vec!["text", "image", "pdf"]);
    assert!(gemini.capabilities.tools);
    assert!(gemini.variants.iter().any(|v| v.id == "xhigh"));
    assert_eq!(gemini.cost.len(), 1);
    assert!((gemini.cost[0].input - 1.5).abs() < 1e-6);
    assert!((gemini.cost[0].output - 7.5).abs() < 1e-6);
    assert!((gemini.cost[0].cache.read - 0.075).abs() < 1e-6);

    let free = &models[1];
    assert_eq!(free.cost[0].input, 0.0);
    assert!(free.variants.is_empty());

    let embed = &models[2];
    assert_eq!(embed.kind.as_deref(), Some("embedding"));
    assert!(!embed.capabilities.tools);
}

#[test]
fn apply_builtin_providers_registers_nous_without_network() {
    let mut catalog = Catalog::default();
    apply_builtin_providers(&mut catalog);
    let provider = catalog.provider("nous").expect("nous provider");
    assert_eq!(provider.name, "Nous Research");
    assert_eq!(provider.env, vec!["NOUS_API_KEY".to_owned()]);
    let resolved = catalog.resolve("nous/google/gemini-4-hydrogen").unwrap();
    assert_eq!(resolved.base_url, NOUS_BASE_URL);
    assert_eq!(resolved.protocol, Protocol::OpenAiChat);
    assert!((resolved.model.cost[0].input - 1.5).abs() < 1e-6);
}

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use escape_llm::catalog::discovery::{
    DiscoveryApi, DiscoveryAuth, apply_discovered_models, fetch_discovery, parse_discovery_body,
};
use escape_llm::catalog::refresh::client;
use escape_llm::{Catalog, ModelInfo};
use zeroize::Zeroizing;

use crate::{BARE_LIST, chat_target, serve};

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
    assert!(
        matches!(error, escape_llm::LlmError::Config { .. }),
        "{error}"
    );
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

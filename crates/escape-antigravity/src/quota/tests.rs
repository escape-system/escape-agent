use super::*;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use tokio::net::TcpListener;

#[test]
fn parses_rfc3339_utc() {
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:05.250Z"), Some(5250));
    assert_eq!(
        parse_rfc3339_ms("2026-11-14T00:00:00Z"),
        Some(1_794_614_400_000)
    );
    // Explicit offset is normalized to UTC.
    assert_eq!(
        parse_rfc3339_ms("2026-11-14T00:00:00+02:00"),
        Some(1_794_614_400_000 - 7_200_000)
    );
    // Short/long fractional parts are padded/truncated, never sliced by byte.
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.5Z"), Some(500));
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.123456Z"), Some(123));
}

#[test]
fn parse_rfc3339_rejects_multibyte_fraction_without_panicking() {
    // Non-ASCII / non-digit fractional characters must never panic or silently normalize.
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.ΩΩΩZ"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.1Ω2Z"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.ΩZ"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.Z"), None);
    assert_eq!(parse_rfc3339_ms("2026-02-31T00:00:00Z"), None);
}

#[test]
fn parse_rfc3339_rejects_out_of_range_clock_components() {
    assert_eq!(parse_rfc3339_ms("1970-01-01T25:99:99Z"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:99:00Z"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:99Z"), None);
    assert_eq!(parse_rfc3339_ms("1970-13-01T00:00:00Z"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00+25:00"), None);
}

#[test]
fn parse_rfc3339_rejects_malformed_shapes() {
    assert_eq!(parse_rfc3339_ms(""), None);
    assert_eq!(parse_rfc3339_ms("2026-11-14"), None);
    assert_eq!(parse_rfc3339_ms("not-a-date"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00"), None);
    assert_eq!(parse_rfc3339_ms("1970-01-01T00:00Z"), None);
}

#[tokio::test]
async fn fetches_hub_models_and_gemini_cli_quota() {
    let app = Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "models": {
                            "claude-sonnet-4-6": {
                                "displayName": "Claude Sonnet 4.6",
                                "maxTokens": 200_000,
                                "maxOutputTokens": 64_000,
                                "quotaInfo": { "remainingFraction": 0.25, "resetTime": "2026-11-14T00:00:00Z" }
                            },
                            "gemini-3-flash": {
                                "supportsThinking": true,
                                "quotaInfo": { "remainingFraction": 0.80 }
                            }
                        }
                    })),
                )
            }),
        )
        .route(
            "/v1internal:retrieveUserQuota",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "buckets": [
                            { "modelId": "gemini-2.5-pro", "remainingFraction": 0.60 }
                        ]
                    })),
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let endpoints = AntigravityEndpoints::mock(&format!("http://127.0.0.1:{port}"));
    let res = fetch_account_quota(
        &reqwest::Client::new(),
        &endpoints,
        &VersionTracker::new(),
        "ya29.tok",
        Some("proj-1"),
        100_000,
    )
    .await
    .expect("quota fetch");

    assert!(res.warning.is_none());
    assert_eq!(res.discovered_models.len(), 2);
    let claude = res.cached_quota.groups.get("claude").expect("claude");
    assert!((claude.used_percent.unwrap_or_default() - 75.0).abs() < 0.01);
    let cli = res.cached_quota.groups.get("gemini-cli").expect("cli");
    assert!((cli.used_percent.unwrap_or_default() - 40.0).abs() < 0.01);
}

#[tokio::test]
async fn gemini_cli_per_model_buckets_stay_visible_next_to_the_aggregate() {
    let app = Router::new()
        .route(
            "/v1internal:fetchAvailableModels",
            post(|| async { (StatusCode::OK, Json(serde_json::json!({ "models": {} }))) }),
        )
        .route(
            "/v1internal:retrieveUserQuota",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "buckets": [
                            { "modelId": "gemini-2.5-pro", "remainingFraction": 0.0 },
                            { "modelId": "gemini-2.5-flash", "remainingFraction": 0.9 },
                            { "remainingFraction": 0.5 }
                        ]
                    })),
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let endpoints = AntigravityEndpoints::mock(&format!("http://127.0.0.1:{port}"));
    let res = fetch_account_quota(
        &reqwest::Client::new(),
        &endpoints,
        &VersionTracker::new(),
        "ya29.tok",
        Some("proj-1"),
        100_000,
    )
    .await
    .expect("quota fetch");

    let groups = &res.cached_quota.groups;
    let aggregate = groups.get("gemini-cli").expect("aggregate group");
    assert!(
        (aggregate.used_percent.unwrap_or_default() - 100.0).abs() < 0.01,
        "aggregate keeps the min-remaining merge: {aggregate:?}"
    );

    let pro = groups
        .get("gemini-cli:gemini-2.5-pro")
        .expect("per-model pro bucket");
    assert!((pro.used_percent.unwrap_or_default() - 100.0).abs() < 0.01);
    let flash = groups
        .get("gemini-cli:gemini-2.5-flash")
        .expect("per-model flash bucket");
    assert!(
        (flash.used_percent.unwrap_or_default() - 10.0).abs() < 0.01,
        "healthy model must not be hidden by the exhausted one: {flash:?}"
    );
    // A bucket without `modelId` contributes only to the aggregate group.
    assert!(!groups.contains_key("gemini-cli:"));
}

#[test]
fn dynamic_hub_quota_groups_separate_argon_hydrogen_and_claude_pools() {
    let mut groups = BTreeMap::new();
    let models = vec![
        DiscoveredModelInfo {
            id: "gemini-4-argon-low".into(),
            display_name: Some("Gemini 4 Argon (Low)".into()),
            max_tokens: Some(1_048_576),
            max_output_tokens: Some(65_535),
            supports_thinking: true,
            remaining_fraction: Some(0.81),
            reset_time_ms: Some(1_795_891_100_000),
        },
        DiscoveredModelInfo {
            id: "gemini-4-argon-high".into(),
            display_name: Some("Gemini 4 Argon (High)".into()),
            max_tokens: Some(1_048_576),
            max_output_tokens: Some(65_535),
            supports_thinking: true,
            remaining_fraction: Some(0.81),
            reset_time_ms: Some(1_795_891_100_000),
        },
        DiscoveredModelInfo {
            id: "gemini-4-hydrogen-high".into(),
            display_name: Some("Gemini 4 Hydrogen (High)".into()),
            max_tokens: Some(1_048_576),
            max_output_tokens: Some(65_535),
            supports_thinking: true,
            remaining_fraction: Some(0.01),
            reset_time_ms: Some(1_795_297_700_000),
        },
        DiscoveredModelInfo {
            id: "gemini-4-neon-xhigh".into(),
            display_name: Some("Gemini 4 Neon (Extra High)".into()),
            max_tokens: Some(1_048_576),
            max_output_tokens: Some(65_535),
            supports_thinking: true,
            remaining_fraction: Some(0.01),
            reset_time_ms: Some(1_795_297_700_000),
        },
        DiscoveredModelInfo {
            id: "claude-opus-5-5-high".into(),
            display_name: Some("Claude Opus 5.5 (High)".into()),
            max_tokens: Some(200_000),
            max_output_tokens: Some(64_000),
            supports_thinking: true,
            remaining_fraction: Some(0.50),
            reset_time_ms: Some(1_795_891_100_000),
        },
    ];

    populate_hub_quota_groups(&mut groups, &models);

    let argon = groups.get("pool:gemini-4-argon").expect("argon pool");
    assert_eq!(argon.label.as_deref(), Some("Gemini 4 Argon"));
    assert!((argon.remaining_fraction.unwrap_or_default() - 0.81).abs() < 1e-6);
    assert_eq!(argon.models, vec!["gemini-4-argon"]);

    let hydrogen = groups
        .get("pool:gemini-4-hydrogen")
        .expect("hydrogen+neon pool");
    assert_eq!(
        hydrogen.label.as_deref(),
        Some("Gemini 4 Hydrogen / Gemini 4 Neon")
    );
    assert!((hydrogen.remaining_fraction.unwrap_or_default() - 0.01).abs() < 1e-6);
    assert_eq!(hydrogen.models, vec!["gemini-4-hydrogen", "gemini-4-neon"]);

    let claude = groups.get("pool:claude-opus-5-5").expect("claude 5.5 pool");
    assert_eq!(claude.label.as_deref(), Some("Claude Opus 5.5"));
    assert!((claude.remaining_fraction.unwrap_or_default() - 0.50).abs() < 1e-6);
}

#[test]
fn hub_quota_group_classifies_helium_as_gemini_flash() {
    assert_eq!(
        hub::classify_hub_quota_group("gemini-4-helium-xhigh"),
        Some("gemini-flash")
    );
}

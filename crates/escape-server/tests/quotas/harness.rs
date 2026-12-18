use std::collections::HashMap;
use std::sync::Arc;

use escape_antigravity::{
    AntigravityConfig, AntigravityEndpoints, AntigravityService, AntigravityTokenExchange,
};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, ProviderRateLimit, SharedLlmClient};
use escape_server::AppState;
use escape_store::{NewCredential, NewMessage, NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::{Value, json};

use crate::mocks::{MockServer, start_mock_upstream};

pub(crate) struct QuotaHarness {
    pub(crate) _db: tempfile::TempDir,
    pub(crate) _cfg: tempfile::TempDir,
    pub(crate) state: AppState,
    pub(crate) upstream: MockServer,
}

pub(crate) fn build_config_and_catalog(
    cfg_dir: &std::path::Path,
    base_url: &str,
) -> (Arc<ConfigService>, Catalog) {
    let config_json = json!({
        "model": "opencode-go/glm-5",
        "providers": {
            "openrouter": {
                "name": "OpenRouter",
                "options": { "baseURL": format!("{base_url}/api/v1") }
            },
            "deepseek": {
                "name": "DeepSeek",
                "options": { "baseURL": base_url }
            },
            "opencode-go": {
                "name": "OpenCode Go",
                "settings": {
                    "apiKey": "oc-go-test-key",
                    "baseURL": format!("{base_url}/v1")
                }
            }
        }
    });
    std::fs::write(cfg_dir.join("escape.json"), config_json.to_string()).unwrap();

    let home = cfg_dir.to_string_lossy().into_owned();
    let mut env = HashMap::new();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home);
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        cfg_dir.join("xdg").to_string_lossy().into_owned(),
    );
    env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());

    let config = Arc::new(
        ConfigService::load(LoadOptions {
            directory: cfg_dir.to_path_buf(),
            env,
        })
        .unwrap(),
    );

    let snapshot = catalog_snapshot(base_url);
    let catalog = Catalog::from_snapshot(&snapshot.to_string()).unwrap();
    (config, catalog)
}

/// The models.dev-style provider snapshot the harness installs.
pub(crate) fn catalog_snapshot(base_url: &str) -> Value {
    json!({
        "openrouter": {
            "name": "OpenRouter",
            "models": {
                "anthropic/claude-sonnet-4": {
                    "id": "anthropic/claude-sonnet-4",
                    "api": {
                        "chat-completions": {
                            "base_url": format!("{base_url}/api/v1"),
                            "sdk": {"opencodeai": "@opencode/ai/openrouter"}
                        }
                    }
                }
            }
        },
        "deepseek": {
            "name": "DeepSeek",
            "models": {
                "deepseek-chat": {
                    "id": "deepseek-chat",
                    "api": {
                        "chat-completions": {
                            "base_url": base_url,
                            "sdk": {"opencodeai": "@opencode/ai/deepseek"}
                        }
                    }
                }
            }
        },
        "opencode-go": {
            "name": "OpenCode Go",
            "models": {
                "glm-5": {
                    "id": "glm-5",
                    "api": {
                        "chat-completions": {
                            "base_url": format!("{base_url}/v1"),
                            "sdk": {"opencodeai": "@opencode/ai/openai-compatible"}
                        }
                    }
                }
            }
        },
        // Reached through an environment variable only: no credential row, no
        // `providers` entry. The quota report must still list it.
        "envonly": {
            "name": "Env Only",
            "env": ["PATH"],
            "models": {
                "env-model": {
                    "id": "env-model",
                    "api": {
                        "chat-completions": {
                            "base_url": base_url,
                            "sdk": {"opencodeai": "@opencode/ai/openai-compatible"}
                        }
                    }
                }
            }
        },
        // Known to the catalog, but with no credential, no config key and no
        // environment variable: nothing may surface it in the quota report, not
        // even a captured rate-limit snapshot.
        "uncredentialed": {
            "name": "Uncredentialed",
            "models": {
                "uncred-model": {
                    "id": "uncred-model",
                    "api": {
                        "chat-completions": {
                            "base_url": base_url,
                            "sdk": {"opencodeai": "@opencode/ai/openai-compatible"}
                        }
                    }
                }
            }
        }
    })
}

pub(crate) async fn seed_store_fixtures(store: &Store, directory: &str) {
    store
        .create_credential(NewCredential {
            id: Some("cred_openrouter".to_owned()),
            integration_id: "openrouter".to_owned(),
            label: Some("OpenRouter API Key".to_owned()),
            value: json!({ "type": "key", "key": "sk-or-test-123" }),
            active: Some(true),
        })
        .await
        .unwrap();
    store
        .create_credential(NewCredential {
            id: Some("cred_deepseek".to_owned()),
            integration_id: "deepseek".to_owned(),
            label: Some("DeepSeek API Key".to_owned()),
            value: json!({ "type": "key", "key": "sk-ds-test-456" }),
            active: Some(true),
        })
        .await
        .unwrap();

    let now = now_millis();
    store
        .create_session(NewSession {
            id: "ses_quota_history".to_owned(),
            parent_id: None,
            project_id: "prj_quota".to_owned(),
            directory: directory.to_owned(),
            title: Some("Quota history".to_owned()),
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            time_created: now - 45 * 86_400_000,
        })
        .await
        .unwrap();

    let usage_points = [
        (
            "msg_q1",
            "glm-5",
            2 * 3_600_000,
            1000_i64,
            500_i64,
            0.25_f64,
        ),
        ("msg_q2", "glm-5", 12 * 3_600_000, 2000, 1000, 0.50),
        ("msg_q3", "kimi-k2.5", 3 * 86_400_000, 3000, 1000, 1.00),
        ("msg_q4", "kimi-k2.5", 20 * 86_400_000, 4000, 2000, 2.00),
        ("msg_q5", "qwen3-coder", 40 * 86_400_000, 5000, 5000, 4.00),
    ];
    for (id, model_id, age_ms, input, output, cost) in usage_points {
        let created = now - age_ms;
        store
            .append_message(NewMessage {
                id: id.to_owned(),
                session_id: "ses_quota_history".to_owned(),
                kind: "assistant".to_owned(),
                data: json!({
                    "model": { "providerID": "opencode-go", "id": model_id },
                    "tokens": { "input": input, "output": output, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
                    "cost": cost,
                    "time": { "created": created, "completed": created + 100 }
                }),
                time_created: created,
            })
            .await
            .unwrap();
    }
}

pub(crate) async fn seed_antigravity(store: Arc<Store>, base_url: &str) -> Arc<AntigravityService> {
    let endpoints = AntigravityEndpoints {
        oauth_auth_url: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
        oauth_token_url: format!("{base_url}/token"),
        oauth_userinfo_url: format!("{base_url}/userinfo"),
        antigravity_endpoint: base_url.to_owned(),
        gemini_cli_endpoint: base_url.to_owned(),
        manifest_url: format!("{base_url}/version"),
    };
    let antigravity = Arc::new(
        AntigravityService::in_memory_for_test(
            Some(store),
            AntigravityConfig::default(),
            endpoints,
        )
        .await
        .unwrap(),
    );
    antigravity
        .upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: "1//mock-refresh|proj-1|".to_owned(),
                refresh_token: "1//mock-refresh".to_owned(),
                access: "ya29.mock-access".to_owned(),
                expires: now_millis() + 3_600_000,
                email: Some("quota-user@example.com".to_owned()),
                project_id: "proj-1".to_owned(),
                explicit_project_id: None,
                managed_project_id: None,
            },
            Some("Work Pool".to_owned()),
        )
        .await
        .unwrap();
    antigravity
}

/// The seeded pieces a test may mutate **before** `AppState` is built.
///
/// The quota path re-reads credentials and Antigravity accounts on every
/// request, so mutating these handles after `state_from` is equally valid.
pub(crate) struct HarnessParts {
    pub(crate) db: tempfile::TempDir,
    pub(crate) cfg: tempfile::TempDir,
    pub(crate) store: Arc<Store>,
    pub(crate) llm_client: LlmClient,
    pub(crate) antigravity: Arc<AntigravityService>,
    pub(crate) config: Arc<ConfigService>,
    pub(crate) catalog: Catalog,
    pub(crate) upstream: MockServer,
}

pub(crate) async fn harness_parts() -> HarnessParts {
    let upstream = start_mock_upstream().await;
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let cfg_dir = tempfile::tempdir().unwrap();
    let (config, mut catalog) = build_config_and_catalog(cfg_dir.path(), &upstream.base_url);

    seed_store_fixtures(&store, &cfg_dir.path().to_string_lossy()).await;
    let antigravity = seed_antigravity(Arc::clone(&store), &upstream.base_url).await;
    antigravity.overlay_catalog(&mut catalog);

    let llm_client = LlmClient::new().unwrap();
    llm_client.record_rate_limit(ProviderRateLimit {
        provider_id: "opencode-go".to_owned(),
        credential_id: None,
        model_id: "glm-5".to_owned(),
        observed_at_ms: now_millis(),
        status: 200,
        requests_limit: Some(120),
        requests_remaining: Some(98),
        requests_reset_at_ms: Some(now_millis() + 45_000),
        requests_reset_raw: Some("45s".to_owned()),
        tokens_limit: Some(200_000),
        tokens_remaining: Some(185_500),
        tokens_reset_at_ms: Some(now_millis() + 60_000),
        tokens_reset_raw: Some("60s".to_owned()),
        retry_after_ms: None,
    });

    HarnessParts {
        db,
        cfg: cfg_dir,
        store,
        llm_client,
        antigravity,
        config,
        catalog,
        upstream,
    }
}

pub(crate) fn state_from(parts: &HarnessParts) -> AppState {
    AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 9999,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        parts.cfg.path().to_path_buf(),
    )
    .with_store(Arc::clone(&parts.store))
    .with_config(Arc::clone(&parts.config))
    .with_catalog(Arc::new(parts.catalog.clone()))
    .with_antigravity(Arc::clone(&parts.antigravity))
    .with_llm(Arc::new(SharedLlmClient::new(parts.llm_client.clone())))
}

pub(crate) async fn setup_harness() -> QuotaHarness {
    let parts = harness_parts().await;
    let state = state_from(&parts);
    QuotaHarness {
        _db: parts.db,
        _cfg: parts.cfg,
        state,
        upstream: parts.upstream,
    }
}

//! Catalog parsing, resolution, variants, and configuration overlays.

use std::time::Instant;

use oc_llm::{Activation, Catalog, LlmError, ModelStatus, Protocol};
use serde_json::json;

const FIXTURE: &str = r#"{
  "test": {
    "id": "test",
    "name": "Test Provider",
    "env": ["TEST_API_KEY"],
    "models": {
      "alpha": {
        "id": "alpha",
        "type": "chat",
        "name": "Alpha",
        "family": "alpha",
        "release_date": "2025-01-02",
        "status": "beta",
        "modalities": {"input": ["text", "image/png", "application/pdf"], "output": ["text"]},
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "effort": ["low", "high"], "toggle": true},
          "temperature": true
        },
        "limit": {"context": 100000, "output": 10000},
        "cost": {
          "text": {
            "input": {"price": 1, "cache": {"read": 0.1, "write": {"5m": 1.25, "1h": 2}}},
            "output": {"price": 2}
          }
        },
        "api": {
          "chat-completions": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
          }
        }
      },
      "claude-sonnet-4-5": {
        "id": "claude-sonnet-4-5",
        "type": "chat",
        "name": "Claude Sonnet 4.5",
        "release_date": "2025-09-29",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "budget": {"min": 1024}},
          "temperature": true
        },
        "limit": {"context": 200000, "output": 64000},
        "cost": {"text": {"input": {"price": 3}, "output": {"price": 15}}},
        "api": {
          "messages": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/anthropic"}
          }
        }
      },
      "gemini-pro": {
        "id": "gemini-pro",
        "type": "chat",
        "name": "Gemini Pro",
        "release_date": "2025-02-01",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "budget": {"min": 0, "max": 24576}},
          "temperature": true
        },
        "limit": {"context": 1000000, "output": 65536},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {
          "generate-content": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/google"}
          }
        }
      }
    }
  }
}"#;

fn catalog() -> Catalog {
    Catalog::from_snapshot(FIXTURE).expect("fixture parses")
}

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}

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
    let catalog = Catalog::from_snapshot(oc_llm::catalog::EMBEDDED_SNAPSHOT).unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_millis() < 1_000,
        "embedded snapshot took {elapsed:?}"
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
    let catalog = Catalog::from_snapshot(oc_llm::catalog::EMBEDDED_SNAPSHOT).unwrap();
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
    let catalog = Catalog::from_snapshot(oc_llm::catalog::EMBEDDED_SNAPSHOT).unwrap();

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
fn hungerg_max_survives_models_dev_and_reasoning_config_overlays() {
    let snapshot = r#"{
      "opencode-go": {
        "id": "opencode-go",
        "name": "OpenCode Go",
        "env": [],
        "npm": "@ai-sdk/openai-compatible",
        "api": "https://opencode.ai/inference/go/openai/v1",
        "models": {
          "hungerg-free": {
            "id": "hungerg-free",
            "name": "HungerG Free",
            "reasoning": true,
            "reasoning_options": [],
            "tool_call": true,
            "limit": {"context": 1000000, "output": 65536},
            "cost": {"input": 0, "output": 0}
          },
          "stealth-without-max": {
            "id": "stealth-without-max",
            "name": "Stealth Without Max",
            "reasoning": true,
            "reasoning_options": [],
            "tool_call": true,
            "limit": {"context": 1000000, "output": 65536},
            "cost": {"input": 0, "output": 0}
          }
        }
      }
    }"#;
    let mut catalog = Catalog::from_snapshot(snapshot).unwrap();
    assert_eq!(
        catalog
            .resolve("opencode-go/hungerg-free#max")
            .unwrap()
            .settings()["reasoningEffort"],
        "max"
    );
    assert!(
        catalog
            .resolve("opencode-go/stealth-without-max#max")
            .is_err()
    );

    let config = json!({
        "opencode-go": {
            "models": {
                "hungerg-free": {
                    "capabilities": {"reasoning": {"supported": true}}
                }
            }
        }
    });
    catalog.apply_config(&config).unwrap();
    let resolved = catalog.resolve("opencode-go/hungerg-free#max").unwrap();
    assert_eq!(resolved.model_id(), "hungerg-free");
    assert_eq!(resolved.settings()["reasoningEffort"], "max");
    assert_eq!(resolved.model.variants.len(), 1);
}

#[test]
fn cohere_chat_route_synthesizes_toggle_and_budget_variants() {
    // `cohere/chat` is the same native Cohere package as `cohere`; before the
    // fix it fell through to the generic OpenAI-chat branch and lost the
    // thinking toggle.
    let snapshot = r#"{
      "cohere": {
        "id": "cohere", "name": "Cohere", "env": [],
        "models": {
          "command-a-reasoning": {
            "id": "command-a-reasoning", "type": "chat", "name": "Command A Reasoning",
            "release_date": "2025-08-01",
            "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true, "toggle": true}},
            "limit": {"context": 128000, "output": 32000},
            "api": {"chat-completions": {"base_url": "https://api.cohere.com/v2", "sdk": {"opencodeai": "@opencode/ai/providers/cohere/chat"}}}
          }
        }
      }
    }"#;
    let catalog = Catalog::from_snapshot(snapshot).unwrap();
    let model = catalog.resolve("cohere/command-a-reasoning").unwrap();
    let ids: Vec<&str> = model.model.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ids, vec!["none", "thinking"]);
    assert_eq!(
        catalog
            .resolve("cohere/command-a-reasoning#thinking")
            .unwrap()
            .settings()["thinking"]["type"],
        "enabled"
    );
}

#[test]
fn errors_have_no_candidate_panic_on_empty() {
    let catalog = Catalog::from_snapshot(FIXTURE).unwrap();
    let error = catalog.resolve("missing/x").unwrap_err();
    assert!(matches!(error, LlmError::UnknownProvider { .. }));
}

const UPSTREAM_VARIANT_FIXTURE: &str = r#"{
  "deepseek": {
    "id": "deepseek",
    "name": "DeepSeek",
    "env": ["DEEPSEEK_API_KEY"],
    "models": {
      "deepseek-v4-pro": {
        "id": "deepseek-v4-pro",
        "type": "chat",
        "name": "DeepSeek V4 Pro",
        "release_date": "2026-01-01",
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "toggle": true, "effort": ["low", "high", "max"]}
        },
        "limit": {"context": 128000, "output": 32000},
        "api": {
          "chat-completions": {
            "base_url": "https://api.deepseek.com/v1",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible", "opencodeai": "@opencode/ai/providers/deepseek"}
          }
        }
      }
    }
  },
  "zai": {
    "id": "zai",
    "name": "Z.AI",
    "env": ["ZHIPU_API_KEY"],
    "models": {
      "glm-4.5": {
        "id": "glm-4.5",
        "type": "chat",
        "name": "GLM 4.5",
        "release_date": "2025-08-01",
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "toggle": true}
        },
        "limit": {"context": 128000, "output": 32000},
        "api": {
          "chat-completions": {
            "base_url": "https://open.bigmodel.cn/api/paas/v4",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible", "opencodeai": "@opencode/ai/providers/zai/chat"}
          }
        }
      }
    }
  },
  "openrouter": {
    "id": "openrouter",
    "name": "OpenRouter",
    "env": ["OPENROUTER_API_KEY"],
    "models": {
      "reasoner": {
        "id": "reasoner",
        "type": "chat",
        "name": "Reasoner",
        "release_date": "2026-01-01",
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "toggle": true, "effort": ["default", "low", "high"]}
        },
        "limit": {"context": 128000, "output": 32000},
        "api": {
          "chat-completions": {
            "base_url": "https://openrouter.ai/api/v1",
            "sdk": {"aisdk": "@openrouter/ai-sdk-provider", "opencodeai": "@opencode/ai/providers/openrouter"}
          }
        }
      }
    }
  },
  "anthropic": {
    "id": "anthropic",
    "name": "Anthropic",
    "env": ["ANTHROPIC_API_KEY"],
    "models": {
      "claude-haiku-5-5": {
        "id": "claude-haiku-5-5",
        "type": "chat",
        "name": "Claude Haiku 5.5",
        "release_date": "2026-02-01",
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "toggle": true, "effort": ["low", "medium", "high"]}
        },
        "limit": {"context": 200000, "output": 64000},
        "api": {
          "messages": {
            "base_url": "https://api.anthropic.com/v1",
            "sdk": {"aisdk": "@ai-sdk/anthropic", "opencodeai": "@opencode/ai/providers/anthropic"}
          }
        }
      },
      "custom-messages": {
        "id": "custom-messages",
        "type": "chat",
        "name": "Custom Messages",
        "release_date": "2026-02-01",
        "capabilities": {
          "tools": {"supported": true},
          "reasoning": {"supported": true, "effort": ["low", "high"]}
        },
        "limit": {"context": 128000, "output": 32000},
        "api": {
          "messages": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/anthropic", "opencodeai": "@opencode/ai/providers/anthropic-compatible"}
          }
        }
      }
    }
  }
}"#;

#[test]
fn upstream_standardized_thinking_variants_and_wire_payloads() {
    let catalog = Catalog::from_snapshot(UPSTREAM_VARIANT_FIXTURE).unwrap();

    // toggle + effort combines `none` before effort tiers for providers that define toggle.
    let ds = catalog.resolve("deepseek/deepseek-v4-pro").unwrap();
    let ds_ids: Vec<&str> = ds.model.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(ds_ids, vec!["none", "low", "high", "max"]);
    assert_eq!(
        catalog
            .resolve("deepseek/deepseek-v4-pro#high")
            .unwrap()
            .body()["thinking"]["type"],
        "enabled"
    );
    assert_eq!(
        catalog
            .resolve("deepseek/deepseek-v4-pro#none")
            .unwrap()
            .body()["thinking"]["type"],
        "disabled"
    );

    // Z.AI toggle models synthesize `none` + `thinking` rather than empty variants.
    let glm = catalog.resolve("zai/glm-4.5#thinking").unwrap();
    assert_eq!(glm.settings()["thinking"]["type"], "enabled");
    assert_eq!(glm.settings()["thinking"]["clear_thinking"], false);

    // `default` in `effort` is stripped while OpenRouter emits nested `reasoning` settings.
    let or = catalog.resolve("openrouter/reasoner").unwrap();
    let or_ids: Vec<&str> = or.model.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(or_ids, vec!["none", "low", "high"]);
    assert_eq!(
        catalog
            .resolve("openrouter/reasoner#high")
            .unwrap()
            .settings()["reasoning"]["effort"],
        "high"
    );

    // Claude with toggle+effort preserves `none` before efforts; non-Claude Messages preserves `effort`.
    let haiku = catalog.resolve("anthropic/claude-haiku-5-5").unwrap();
    let haiku_ids: Vec<&str> = haiku.model.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(haiku_ids, vec!["none", "low", "medium", "high"]);
    let custom = catalog.resolve("anthropic/custom-messages#high").unwrap();
    assert_eq!(custom.settings()["effort"], "high");
}

const RESPONSES_FEED_FIXTURE: &str = r#"{
  "object": "list",
  "data": [
    {
      "id": "subq-savant-1.4-free",
      "canonical_id": "subquadratic/subq-savant-1.4",
      "type": "chat",
      "name": "SubQ Savant 1.4 Free",
      "release_date": "2026-12-06",
      "modalities": {"input": ["text", "image/png", "application/pdf"], "output": ["text"]},
      "capabilities": {
        "tools": {"supported": true},
        "reasoning": {"supported": true, "default": {"type": "effort", "value": "high"}, "effort": ["low", "high", "max"]},
        "temperature": false
      },
      "limit": {"context": 4194304, "output": 4194304},
      "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}},
      "api": {
        "responses": {
          "base_url": "https://opencode.ai/inference/go/openai/v1",
          "sdk": {"aisdk": "@ai-sdk/openai", "opencodeai": "@opencode/ai/providers/openai-compatible/responses"}
        }
      },
      "recommended_api": "responses"
    },
    {
      "id": "gpt-6-luna",
      "type": "chat",
      "name": "GPT-6 Luna",
      "release_date": "2026-10-01",
      "capabilities": {
        "tools": {"supported": true},
        "reasoning": {"supported": true, "effort": ["none", "low", "medium", "high", "xhigh", "max"]}
      },
      "limit": {"context": 400000, "output": 128000},
      "api": {
        "chat-completions": {
          "base_url": "https://opencode.ai/inference/go/openai/v1",
          "sdk": {"aisdk": "@ai-sdk/openai", "opencodeai": "@opencode/ai/providers/openai/chat"}
        },
        "responses": {
          "base_url": "https://opencode.ai/inference/go/openai/v1",
          "sdk": {"aisdk": "@ai-sdk/openai", "opencodeai": "@opencode/ai/providers/openai/responses"}
        }
      },
      "recommended_api": "responses"
    },
    {
      "id": "gemini-4-argon",
      "type": "chat",
      "name": "Gemini 4 Argon",
      "release_date": "2026-11-01",
      "capabilities": {
        "tools": {"supported": true},
        "reasoning": {"supported": true, "effort": ["low", "medium", "high"]}
      },
      "limit": {"context": 1000000, "output": 65536},
      "api": {
        "generate-content": {
          "base_url": "https://opencode.ai/inference/go/google/v1beta",
          "sdk": {"aisdk": "@ai-sdk/google", "opencodeai": "@opencode/ai/providers/google"}
        },
        "interactions": {
          "base_url": "https://opencode.ai/inference/go/google/v1beta",
          "sdk": {"aisdk": "@ai-sdk/google", "opencodeai": "@opencode/ai/providers/google/interactions"}
        }
      },
      "recommended_api": "interactions"
    }
  ]
}"#;

#[test]
fn responses_protocol_and_variants_are_derived_deterministically() {
    let models =
        oc_llm::catalog::refresh::parse_provider_models(RESPONSES_FEED_FIXTURE, "opencode-go")
            .unwrap();
    let savant = models
        .iter()
        .find(|m| m.id == "subq-savant-1.4-free")
        .unwrap();
    assert_eq!(savant.protocol, Protocol::OpenAiResponses);
    assert_eq!(
        savant.canonical.as_deref(),
        Some("subquadratic/subq-savant-1.4")
    );
    assert_eq!(savant.capabilities.temperature, Some(false));
    let savant_variants: Vec<&str> = savant.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(savant_variants, vec!["low", "high", "max"]);

    let gpt = models.iter().find(|m| m.id == "gpt-6-luna").unwrap();
    assert_eq!(gpt.protocol, Protocol::OpenAiResponses);
    let gpt_variants: Vec<&str> = gpt.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(
        gpt_variants,
        vec!["none", "low", "medium", "high", "xhigh", "max"]
    );

    let argon = models.iter().find(|m| m.id == "gemini-4-argon").unwrap();
    assert_eq!(argon.protocol, Protocol::GeminiInteractions);

    let mut catalog = Catalog::default();
    catalog.upsert_provider(oc_llm::ProviderInfo {
        id: "opencode-go".to_owned(),
        canonical: None,
        name: "OpenCode Go".to_owned(),
        activation: Activation::Auto,
        package: "@opencode/ai/providers/openai-compatible".to_owned(),
        compatibility: None,
        settings: None,
        headers: None,
        body: None,
        env: Vec::new(),
    });
    oc_llm::catalog::refresh::apply_provider_models(&mut catalog, "opencode-go", models);

    let resolved = catalog
        .resolve("opencode-go/subq-savant-1.4-free#max")
        .unwrap();
    assert_eq!(resolved.protocol, Protocol::OpenAiResponses);
    assert_eq!(resolved.settings()["reasoningEffort"], "max");
    assert_eq!(resolved.settings()["reasoningSummary"], "auto");
    assert_eq!(
        resolved.settings()["include"],
        json!(["reasoning.encrypted_content"])
    );
}

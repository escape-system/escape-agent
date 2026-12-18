use escape_llm::{Activation, Catalog, LlmError, Protocol};
use serde_json::json;

use crate::FIXTURE;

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
        escape_llm::catalog::refresh::parse_provider_models(RESPONSES_FEED_FIXTURE, "opencode-go")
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
    catalog.upsert_provider(escape_llm::ProviderInfo {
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
    escape_llm::catalog::refresh::apply_provider_models(&mut catalog, "opencode-go", models);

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

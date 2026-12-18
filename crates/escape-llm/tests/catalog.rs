//! Catalog parsing, resolution, variants, and configuration overlays.

use escape_llm::Catalog;

#[path = "catalog/basics.rs"]
mod basics;
#[path = "catalog/variants.rs"]
mod variants;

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

pub(crate) fn catalog() -> Catalog {
    Catalog::from_snapshot(FIXTURE).expect("fixture parses")
}

pub(crate) fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}

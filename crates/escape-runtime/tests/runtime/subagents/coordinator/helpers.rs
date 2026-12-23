//! Shared catalog fixtures and credential seeding for coordinator tests.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::support::*;

/// Root sessions must run at Complex Level 4 to open/continue an organizer
/// (frozen harness rule; organizer requires Level >= 4).
pub(super) async fn enable_l4(harness: &Harness) {
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "subagentMode": "complex",
                    "flags": { "complex": { "enabled": true, "level": 4 } }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch organizer L4 flags");
}

#[derive(Debug)]
struct AgHook;

impl escape_llm::LlmTransportHook for AgHook {
    fn handles(&self, _request: &escape_llm::LlmRequest) -> bool {
        false
    }

    fn stream(&self, _request: escape_llm::LlmRequest) -> escape_llm::HookStreamFuture {
        unreachable!()
    }

    fn dynamic_models(&self) -> Vec<escape_llm::ModelInfo> {
        let snap = json!({
            "google": {
                "id": "google",
                "name": "Google",
                "env": ["GOOGLE_API_KEY"],
                "models": {
                    "antigravity-gemini-4-hydrogen": chat_entry("antigravity-gemini-4-hydrogen", "Gemini 4 Hydrogen (Antigravity)", None, true, 200_000)
                }
            }
        });
        escape_llm::Catalog::from_snapshot(&snap.to_string())
            .expect("ag snap")
            .models()
    }
}

pub(super) fn chat_entry(
    id: &str,
    name: &str,
    status: Option<&str>,
    tools: bool,
    ctx: u64,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), json!(id));
    obj.insert("type".to_owned(), json!("chat"));
    obj.insert("name".to_owned(), json!(name));
    obj.insert("release_date".to_owned(), json!("2026-01-01"));
    obj.insert(
        "modalities".to_owned(),
        json!({"input": ["text"], "output": ["text"]}),
    );
    obj.insert(
        "capabilities".to_owned(),
        json!({"tools": {"supported": tools}, "temperature": true}),
    );
    obj.insert(
        "limit".to_owned(),
        json!({"context": ctx, "output": 16_000}),
    );
    obj.insert(
        "cost".to_owned(),
        json!({"text": {"input": {"price": 1}, "output": {"price": 2}}}),
    );
    obj.insert(
        "api".to_owned(),
        json!({"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}),
    );
    if let Some(st) = status {
        obj.insert("status".to_owned(), json!(st));
    }
    Value::Object(obj)
}

pub(super) async fn seed_selectable_catalog_and_creds(harness: &Harness) {
    let mut embed = chat_entry("embed", "Embed", None, false, 8_192);
    embed["type"] = json!("embedding");
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000),
                "beta": chat_entry("beta", "Beta", None, true, 100_000),
                "hidden-one": chat_entry("hidden-one", "Hidden One", None, true, 100_000),
                "deprecated-one": chat_entry("deprecated-one", "Deprecated", Some("deprecated"), true, 100_000),
                "no-tools": chat_entry("no-tools", "No Tools", None, false, 100_000),
                "embed": embed,
            }
        },
        "google": {
            "id": "google",
            "name": "Google",
            "env": ["GOOGLE_API_KEY"],
            "models": {
                "gemini-2.5-pro": chat_entry("gemini-2.5-pro", "Raw Gemini 2.5 Pro", None, true, 1_000_000)
            }
        }
    });
    harness.config.catalog.replace(
        escape_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    harness.config.client.set_hook(Some(Arc::new(AgHook)));
    for (id, int_id, val) in [
        (
            "cred_test",
            "test",
            json!({"type": "key", "key": "sk-test"}),
        ),
        (
            "cred_google_oauth",
            "google",
            json!({"type": "oauth", "access": "ya29.test"}),
        ),
    ] {
        harness
            .store
            .create_credential(escape_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: val,
                active: Some(true),
            })
            .await
            .expect("cred");
    }
}

pub(super) async fn seed_curated_catalog_and_creds(harness: &Harness) {
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000),
                "beta": chat_entry("beta", "Beta", None, true, 100_000),
                "unlisted": chat_entry("unlisted", "Unlisted", None, true, 100_000),
            }
        },
        "other": {
            "id": "other",
            "name": "Other Provider",
            "env": ["OTHER_API_KEY"],
            "models": {
                "gamma": chat_entry("gamma", "Gamma", None, true, 100_000),
                "noted-only": chat_entry("noted-only", "Noted Only", None, true, 100_000),
            }
        }
    });
    harness.config.catalog.replace(
        escape_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    for (id, int_id) in [("cred_test", "test"), ("cred_other", "other")] {
        harness
            .store
            .create_credential(escape_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: json!({"type": "key", "key": "sk-test"}),
                active: Some(true),
            })
            .await
            .expect("cred");
    }
}

pub(super) fn curated_test_config() -> Value {
    json!({
        "agents": {
            "general": { "model": "test/beta" },
            "organizer": { "model": "test/beta" }
        },
        "models": {
            "restrict_coordinators": true,
            "chain": ["test/beta"],
            "favorites": ["test/alpha"],
            "notes": {
                "test/beta": "primary curated",
                "other/noted-only": "note alone does not whitelist"
            }
        }
    })
}

pub(super) async fn seed_google_oauth_without_hook(harness: &Harness) {
    let custom_catalog = json!({
        "test": {
            "id": "test",
            "name": "Test Provider",
            "env": ["TEST_API_KEY"],
            "models": {
                "alpha": chat_entry("alpha", "Alpha", None, true, 100_000)
            }
        },
        "google": {
            "id": "google",
            "name": "Google",
            "env": ["GOOGLE_API_KEY"],
            "models": {
                "gemini-3.1-pro-preview": chat_entry("gemini-3.1-pro-preview", "Direct Gemini 3.1 Pro", None, true, 1_000_000)
            }
        }
    });
    harness.config.catalog.replace(
        escape_llm::Catalog::from_snapshot(&custom_catalog.to_string()).expect("custom catalog"),
    );
    for (id, int_id, val) in [
        (
            "cred_test",
            "test",
            json!({"type": "key", "key": "sk-test"}),
        ),
        (
            "cred_google_oauth",
            "google",
            json!({"type": "oauth", "access": "[REDACTED_SECRET]"}),
        ),
    ] {
        harness
            .store
            .create_credential(escape_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: int_id.to_owned(),
                label: Some(int_id.to_owned()),
                value: val,
                active: Some(true),
            })
            .await
            .expect("cred");
    }
}

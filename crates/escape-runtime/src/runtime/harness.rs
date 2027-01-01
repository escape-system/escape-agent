//! Registry of external-harness turn hooks (`HarnessTurnHook`).
//!
//! Multiple subscription-backed or external-runtime providers (Antigravity ACP,
//! Claude ACP, Codex ACP, Gemini CLI, Copilot ACP, …) can be registered
//! simultaneously and looked up per model or provider.

use std::sync::{Arc, RwLock};

use escape_llm::{Catalog, ModelInfo, ResolvedModel};
use escape_tools::key_health::KeyHealthProvider;
use escape_types::ModelRef;

use super::HarnessTurnHook;

/// Thread-safe registry of [`HarnessTurnHook`] implementations attached to a
/// [`Runtime`](crate::Runtime).
#[derive(Default)]
pub struct HarnessRegistry {
    hooks: RwLock<Vec<Arc<dyn HarnessTurnHook>>>,
}

impl std::fmt::Debug for HarnessRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let labels: Vec<String> = self
            .all()
            .into_iter()
            .map(|hook| hook.runtime_label().to_owned())
            .collect();
        formatter
            .debug_struct("HarnessRegistry")
            .field("hooks", &labels)
            .finish()
    }
}

impl HarnessRegistry {
    /// Creates an empty registry with no external harness hooks attached.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces all registered hooks with `hook` (single-slot compatibility).
    pub fn set(&self, hook: Arc<dyn HarnessTurnHook>) {
        let mut hooks = self
            .hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        hooks.clear();
        hooks.push(hook);
    }

    /// Registers an additional hook alongside any already registered hooks.
    pub fn register(&self, hook: Arc<dyn HarnessTurnHook>) {
        self.hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(hook);
    }

    /// Returns a snapshot of all registered hooks in registration order.
    #[must_use]
    pub fn all(&self) -> Vec<Arc<dyn HarnessTurnHook>> {
        self.hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the first registered hook, if any (single-slot compatibility).
    #[must_use]
    pub fn first(&self) -> Option<Arc<dyn HarnessTurnHook>> {
        self.hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .first()
            .cloned()
    }

    /// Returns the first registered hook that handles `model`.
    #[must_use]
    pub fn hook_for_ref(&self, model: &ModelRef) -> Option<Arc<dyn HarnessTurnHook>> {
        self.hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|hook| hook.handles(model))
            .cloned()
    }

    /// Returns the first registered hook that handles `model`.
    #[must_use]
    pub fn hook_for(&self, model: &ResolvedModel) -> Option<Arc<dyn HarnessTurnHook>> {
        let model_ref = model_ref_from_resolved(model);
        self.hook_for_ref(&model_ref)
    }

    /// Returns `true` when any registered hook handles `model`.
    #[must_use]
    pub fn handles(&self, model: &ModelRef) -> bool {
        self.hooks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|hook| hook.handles(model))
    }

    /// Resolves `reference` dynamically through the matching registered hook.
    #[must_use]
    pub fn resolve_model(&self, catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
        let hooks = self.all();
        if let Ok(parsed) = escape_llm::catalog::parse_reference(reference.trim()) {
            let model_ref = ModelRef {
                id: parsed.id,
                provider_id: parsed.provider,
                variant: parsed
                    .variant
                    .filter(|v| !v.eq_ignore_ascii_case("default")),
                credential_id: None,
            };
            return hooks
                .iter()
                .filter(|hook| hook.handles(&model_ref))
                .find_map(|hook| hook.resolve_model(catalog, reference));
        }
        hooks
            .iter()
            .find_map(|hook| hook.resolve_model(catalog, reference))
    }

    /// Collects dynamic models exposed by all registered hooks.
    #[must_use]
    pub fn dynamic_models(&self) -> Vec<ModelInfo> {
        self.all()
            .into_iter()
            .flat_map(|hook| hook.dynamic_models())
            .collect()
    }

    /// Collects credential/profile pool health snapshots from all registered hooks.
    #[must_use]
    pub fn pool_health(&self, now_ms: i64) -> Vec<KeyHealthProvider> {
        self.all()
            .into_iter()
            .flat_map(|hook| hook.pool_health(now_ms))
            .collect()
    }

    /// Returns `true` when any registered hook reports pool health for `provider`.
    #[must_use]
    pub fn owns_provider(&self, provider: &str, now_ms: i64) -> bool {
        self.all().into_iter().any(|hook| {
            hook.pool_health(now_ms)
                .iter()
                .any(|entry| entry.provider_id.eq_ignore_ascii_case(provider))
        })
    }
}

pub(crate) fn model_ref_from_resolved(model: &ResolvedModel) -> ModelRef {
    ModelRef {
        id: model.model.id.as_str().to_owned(),
        provider_id: model.model.provider_id.as_str().to_owned(),
        variant: model
            .variant
            .as_ref()
            .map(|variant| variant.id.as_str().to_owned()),
        credential_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use escape_llm::{LlmClient, SharedLlmClient};

    struct StubHook {
        provider: &'static str,
        label: &'static str,
    }

    #[async_trait::async_trait]
    impl HarnessTurnHook for StubHook {
        fn handles(&self, model: &ModelRef) -> bool {
            model.provider_id == self.provider
        }

        fn runtime_label(&self) -> &str {
            self.label
        }

        fn resolve_model(&self, catalog: &Catalog, reference: &str) -> Option<ResolvedModel> {
            let parsed = escape_llm::catalog::parse_reference(reference).ok()?;
            if parsed.provider != self.provider {
                return None;
            }
            let client = SharedLlmClient::new(LlmClient::new().expect("client"));
            let mut resolved = client.resolve_model(catalog, "test/alpha").ok()?;
            resolved.model.provider_id = escape_llm::SharedStr::intern(&parsed.provider);
            resolved.model.id = escape_llm::SharedStr::intern(&parsed.id);
            resolved.provider.id = parsed.provider;
            Some(resolved)
        }

        fn pool_health(&self, _now_ms: i64) -> Vec<KeyHealthProvider> {
            vec![KeyHealthProvider {
                provider_id: self.provider.to_owned(),
                keys: Vec::new(),
            }]
        }

        async fn run_turn(
            &self,
            _request: crate::runtime::HarnessTurnRequest,
            _cancel: crate::runtime::HarnessCancelToken,
            _events: tokio::sync::mpsc::UnboundedSender<crate::runtime::HarnessStreamEvent>,
        ) -> crate::runtime::HarnessTurnOutcome {
            unreachable!("not executed in registry unit test")
        }
    }

    #[test]
    fn registry_coexists_routes_and_replaces_for_compat() {
        let registry = HarnessRegistry::new();
        let claude = Arc::new(StubHook {
            provider: "claude-acp",
            label: "Claude ACP",
        });
        let codex = Arc::new(StubHook {
            provider: "codex-acp",
            label: "Codex ACP",
        });
        registry.register(claude);
        registry.register(codex);

        assert_eq!(registry.all().len(), 2);
        assert_eq!(
            registry
                .hook_for_ref(&ModelRef::new("claude-acp", "sonnet-4"))
                .expect("claude hook")
                .runtime_label(),
            "Claude ACP"
        );
        assert_eq!(
            registry
                .hook_for_ref(&ModelRef::new("codex-acp", "gpt-5"))
                .expect("codex hook")
                .runtime_label(),
            "Codex ACP"
        );
        assert!(
            registry
                .hook_for_ref(&ModelRef::new("other", "m1"))
                .is_none()
        );
        assert!(registry.owns_provider("claude-acp", 0));
        assert!(registry.owns_provider("codex-acp", 0));
        assert!(!registry.owns_provider("antigravity-acp", 0));

        // `set` replaces all hooks for single-slot backwards compatibility.
        registry.set(Arc::new(StubHook {
            provider: "gemini-cli",
            label: "Gemini CLI",
        }));
        assert_eq!(registry.all().len(), 1);
        assert_eq!(
            registry.first().expect("first").runtime_label(),
            "Gemini CLI"
        );
        assert!(!registry.handles(&ModelRef::new("claude-acp", "sonnet-4")));
        assert!(registry.handles(&ModelRef::new("gemini-cli", "gemini-2.5-pro")));
    }

    #[test]
    fn registry_resolves_models_only_from_matching_provider_hook() {
        let catalog_json = serde_json::json!({
            "test": {
                "id": "test",
                "name": "Test",
                "env": ["TEST_KEY"],
                "models": {
                    "alpha": {
                        "id": "alpha",
                        "type": "chat",
                        "name": "Alpha",
                        "release_date": "2025-01-02",
                        "modalities": {"input": ["text"], "output": ["text"]},
                        "capabilities": {"tools": {"supported": true}, "temperature": true},
                        "limit": {"context": 100_000, "output": 10_000},
                        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
                        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
                    }
                }
            }
        });
        let catalog = Catalog::from_snapshot(&catalog_json.to_string()).expect("catalog");
        let registry = HarnessRegistry::new();
        registry.register(Arc::new(StubHook {
            provider: "claude-acp",
            label: "Claude ACP",
        }));
        registry.register(Arc::new(StubHook {
            provider: "codex-acp",
            label: "Codex ACP",
        }));

        let resolved = registry
            .resolve_model(&catalog, "codex-acp/gpt-5")
            .expect("codex resolved");
        assert_eq!(resolved.provider.id, "codex-acp");
        assert_eq!(resolved.model.id, "gpt-5");
        assert_eq!(
            registry
                .hook_for(&resolved)
                .expect("hook_for")
                .runtime_label(),
            "Codex ACP"
        );
        assert!(registry.resolve_model(&catalog, "unknown-acp/x").is_none());
    }
}

//! Modular reasoning/thinking dialect registry and package mapping.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::catalog::variants::{ReasoningSupport, synthesize_builtin_variants};
use crate::{ModelInfo, Protocol, Variant};

use super::traits::ReasoningDialect;

#[derive(Debug, Clone)]
enum PackageMatch {
    Exact(&'static str),
    Contains(&'static str),
}

impl PackageMatch {
    fn matches(&self, package: &str) -> bool {
        match self {
            Self::Exact(pattern) => package == *pattern,
            Self::Contains(sub) => package.contains(*sub),
        }
    }
}

struct BuiltinDialectEntry {
    id: &'static str,
    canonical_package: &'static str,
    protocol: Protocol,
    matchers: &'static [(&'static str, bool)], // (pattern, exact)
}

const BUILTIN_DIALECTS: &[BuiltinDialectEntry] = &[
    BuiltinDialectEntry {
        id: "anthropic",
        canonical_package: "@ai-sdk/anthropic",
        protocol: Protocol::AnthropicMessages,
        matchers: &[("@ai-sdk/anthropic", false)],
    },
    BuiltinDialectEntry {
        id: "gemini",
        canonical_package: "@ai-sdk/google",
        protocol: Protocol::Gemini,
        matchers: &[("@ai-sdk/google", true), ("@ai-sdk/google-vertex", false)],
    },
    BuiltinDialectEntry {
        id: "openai-responses",
        canonical_package: "@ai-sdk/openai",
        protocol: Protocol::OpenAiResponses,
        matchers: &[("@ai-sdk/openai", true), ("@ai-sdk/azure", true)],
    },
    BuiltinDialectEntry {
        id: "open-responses",
        canonical_package: "@ai-sdk/openai-compatible",
        protocol: Protocol::OpenAiResponses,
        matchers: &[],
    },
    BuiltinDialectEntry {
        id: "openrouter",
        canonical_package: "@openrouter/ai-sdk-provider",
        protocol: Protocol::OpenAiChat,
        matchers: &[("openrouter", false)],
    },
    BuiltinDialectEntry {
        id: "deepseek",
        canonical_package: "@ai-sdk/deepseek",
        protocol: Protocol::OpenAiChat,
        matchers: &[("deepseek", false)],
    },
    BuiltinDialectEntry {
        id: "zai",
        canonical_package: "@ai-sdk/zhipuai",
        protocol: Protocol::OpenAiChat,
        matchers: &[("zhipuai", false), ("zai-coding-plan", false)],
    },
    BuiltinDialectEntry {
        id: "moonshot",
        canonical_package: "@ai-sdk/moonshotai",
        protocol: Protocol::OpenAiChat,
        matchers: &[("moonshot", false)],
    },
    BuiltinDialectEntry {
        id: "alibaba",
        canonical_package: "@ai-sdk/alibaba",
        protocol: Protocol::OpenAiChat,
        matchers: &[("alibaba", false)],
    },
    BuiltinDialectEntry {
        id: "minimax",
        canonical_package: "@ai-sdk/minimax",
        protocol: Protocol::AnthropicMessages,
        matchers: &[("minimax", false)],
    },
    BuiltinDialectEntry {
        id: "cohere",
        canonical_package: "@ai-sdk/cohere",
        protocol: Protocol::OpenAiChat,
        matchers: &[("cohere", false)],
    },
    BuiltinDialectEntry {
        id: "venice",
        canonical_package: "@opencode/ai/providers/venice",
        protocol: Protocol::OpenAiChat,
        matchers: &[("venice", false)],
    },
    BuiltinDialectEntry {
        id: "deepinfra",
        canonical_package: "@ai-sdk/deepinfra",
        protocol: Protocol::OpenAiChat,
        matchers: &[("deepinfra", false)],
    },
    BuiltinDialectEntry {
        id: "vercel-gateway",
        canonical_package: "@ai-sdk/vercel",
        protocol: Protocol::OpenAiChat,
        matchers: &[("vercel", false)],
    },
    BuiltinDialectEntry {
        id: "cloudflare-ai-gateway",
        canonical_package: "@ai-sdk/cloudflare",
        protocol: Protocol::OpenAiChat,
        matchers: &[("cloudflare-ai-gateway", false)],
    },
    BuiltinDialectEntry {
        id: "workers-ai",
        canonical_package: "workers-ai-provider",
        protocol: Protocol::OpenAiChat,
        matchers: &[("workers-ai", false)],
    },
    BuiltinDialectEntry {
        id: "baseten",
        canonical_package: "@opencode/ai/providers/baseten",
        protocol: Protocol::OpenAiChat,
        matchers: &[("baseten", false)],
    },
    BuiltinDialectEntry {
        id: "nvidia",
        canonical_package: "@opencode/ai/providers/nvidia",
        protocol: Protocol::OpenAiChat,
        matchers: &[("nvidia", false)],
    },
    BuiltinDialectEntry {
        id: "openai-chat",
        canonical_package: "@ai-sdk/openai-compatible",
        protocol: Protocol::OpenAiChat,
        matchers: &[("openai-compatible", false)],
    },
];

/// Parameterized [`ReasoningDialect`] backed by core catalog synthesis primitives.
#[derive(Debug, Clone, Copy)]
struct BuiltinDialect {
    id: &'static str,
    canonical_package: &'static str,
    protocol: Protocol,
}

impl ReasoningDialect for BuiltinDialect {
    fn id(&self) -> &str {
        self.id
    }

    fn synthesize_variants(
        &self,
        model: &ModelInfo,
        package: &str,
        protocol: Protocol,
        support: &ReasoningSupport,
    ) -> Vec<Variant> {
        let effective_package = if package.is_empty() {
            self.canonical_package
        } else {
            package
        };
        let effective_protocol = if protocol == Protocol::Unsupported {
            self.protocol
        } else {
            protocol
        };
        synthesize_builtin_variants(model, effective_package, effective_protocol, support)
    }
}

/// Registry holding built-in and custom [`ReasoningDialect`] implementations.
#[derive(Clone, Default)]
pub struct DialectRegistry {
    by_id: HashMap<String, Arc<dyn ReasoningDialect>>,
    package_overrides: Vec<(String, Arc<dyn ReasoningDialect>)>,
    provider_overrides: HashMap<String, Arc<dyn ReasoningDialect>>,
    builtin_rules: Vec<(PackageMatch, String)>,
}

impl fmt::Debug for DialectRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DialectRegistry")
            .field("dialects", &self.by_id.len())
            .field("package_overrides", &self.package_overrides.len())
            .field("provider_overrides", &self.provider_overrides.len())
            .finish_non_exhaustive()
    }
}

impl DialectRegistry {
    /// Construct a registry preloaded with all built-in reasoning dialects.
    #[must_use]
    pub fn builtin() -> Self {
        let mut reg = Self::default();
        for entry in BUILTIN_DIALECTS {
            let dialect: Arc<dyn ReasoningDialect> = Arc::new(BuiltinDialect {
                id: entry.id,
                canonical_package: entry.canonical_package,
                protocol: entry.protocol,
            });
            reg.by_id.insert(entry.id.to_owned(), dialect);
            for &(pattern, exact) in entry.matchers {
                let matcher = if exact {
                    PackageMatch::Exact(pattern)
                } else {
                    PackageMatch::Contains(pattern)
                };
                reg.builtin_rules.push((matcher, entry.id.to_owned()));
            }
        }
        reg
    }

    /// Register or replace a named dialect (`id` normalized lowercase).
    pub fn register_dialect(&mut self, dialect: Arc<dyn ReasoningDialect>) {
        self.by_id
            .insert(dialect.id().to_ascii_lowercase(), dialect);
    }

    /// Bind a custom dialect directly to a package substring/exact pattern (evaluated before built-ins).
    pub fn register_package_dialect(
        &mut self,
        package_pattern: impl Into<String>,
        dialect: Arc<dyn ReasoningDialect>,
    ) {
        self.register_dialect(Arc::clone(&dialect));
        self.package_overrides
            .push((package_pattern.into(), dialect));
    }

    /// Bind a custom dialect to a specific provider id (highest precedence).
    pub fn register_provider_dialect(
        &mut self,
        provider_id: impl Into<String>,
        dialect: Arc<dyn ReasoningDialect>,
    ) {
        self.register_dialect(Arc::clone(&dialect));
        self.provider_overrides
            .insert(provider_id.into().to_ascii_lowercase(), dialect);
    }

    /// Look up a dialect by id (`"anthropic"`, `"gemini"`, `"openrouter"`, ...).
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&dyn ReasoningDialect> {
        self.by_id.get(&id.to_ascii_lowercase()).map(Arc::as_ref)
    }

    /// Resolve a dialect for `(provider_id, package, protocol)`.
    #[must_use]
    pub fn resolve_for(
        &self,
        provider_id: &str,
        package: &str,
        protocol: Protocol,
    ) -> Option<&dyn ReasoningDialect> {
        let provider_lower = provider_id.to_ascii_lowercase();
        if let Some(custom) = self.provider_overrides.get(&provider_lower) {
            return Some(custom.as_ref());
        }
        if let Some((_, custom)) = self
            .package_overrides
            .iter()
            .rev()
            .find(|(pat, _)| package == pat || package.contains(pat.as_str()))
        {
            return Some(custom.as_ref());
        }
        if let Some((_, dialect_id)) = self.builtin_rules.iter().find(|(m, _)| m.matches(package)) {
            return self.by_id.get(dialect_id).map(Arc::as_ref);
        }
        match protocol {
            Protocol::AnthropicMessages => self.get("anthropic"),
            Protocol::Gemini | Protocol::GeminiInteractions => self.get("gemini"),
            Protocol::OpenAiResponses => self.get("openai-responses"),
            Protocol::OpenAiChat | Protocol::Unsupported => self.get("openai-chat"),
        }
    }

    /// Synthesize variants for `(model, package, protocol, support)`.
    #[must_use]
    pub fn synthesize_variants(
        &self,
        model: &ModelInfo,
        package: &str,
        protocol: Protocol,
        support: &ReasoningSupport,
    ) -> Vec<Variant> {
        let provider_lower = model.provider_id.to_ascii_lowercase();
        if let Some(custom) = self.provider_overrides.get(&provider_lower) {
            return custom.synthesize_variants(model, package, protocol, support);
        }
        if let Some((_, custom)) = self
            .package_overrides
            .iter()
            .rev()
            .find(|(pat, _)| package == pat || package.contains(pat.as_str()))
        {
            return custom.synthesize_variants(model, package, protocol, support);
        }
        synthesize_builtin_variants(model, package, protocol, support)
    }
}

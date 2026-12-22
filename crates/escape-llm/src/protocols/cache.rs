//! Prompt-caching semantics table and OpenAI-chat proxy `cache_control` lookback helper.

use serde_json::{Value, json};

use crate::catalog::Protocol;

/// Maximum number of trailing messages inspected when placing proxy `cache_control` breakpoints.
pub const CACHE_LOOKBACK_BLOCKS: usize = 20;

/// Prompt-caching mode supported by a provider/model route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    /// No prompt-caching metadata should be emitted.
    None,
    /// Provider caches matching prefixes automatically without block markers.
    AutoPrefix,
    /// Route accepts explicit Anthropic-style `cache_control: {"type": "ephemeral"}` markers.
    ExplicitBreakpoints,
}

/// Prompt-caching placement rules for one provider/model route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheSemantics {
    pub mode: CacheMode,
    pub max_breakpoints: usize,
    pub lookback_blocks: usize,
}

impl CacheSemantics {
    /// No explicit breakpoint insertion.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            mode: CacheMode::None,
            max_breakpoints: 0,
            lookback_blocks: 0,
        }
    }

    /// Automatic server-side prefix caching.
    #[must_use]
    pub const fn auto_prefix() -> Self {
        Self {
            mode: CacheMode::AutoPrefix,
            max_breakpoints: 0,
            lookback_blocks: 0,
        }
    }

    /// Explicit ephemeral cache breakpoints with a bounded trailing lookback window.
    #[must_use]
    pub const fn explicit(max_breakpoints: usize, lookback_blocks: usize) -> Self {
        Self {
            mode: CacheMode::ExplicitBreakpoints,
            max_breakpoints,
            lookback_blocks,
        }
    }

    /// Look up caching semantics for a resolved `(provider_id, model_id, base_url, protocol)` route.
    ///
    /// Note: OpenAI-compatible proxies vary in whether they accept Anthropic-style
    /// `cache_control` inside message content arrays, so this helper is opt-in and
    /// is never injected unconditionally into standard `/chat/completions` payloads.
    #[must_use]
    pub fn for_model(
        provider_id: &str,
        model_id: &str,
        base_url: &str,
        protocol: Protocol,
    ) -> Self {
        let provider = provider_id.trim().to_ascii_lowercase();
        let model = model_id.trim().to_ascii_lowercase();
        let base = base_url.trim().to_ascii_lowercase();
        match protocol {
            Protocol::AnthropicMessages => Self::explicit(4, CACHE_LOOKBACK_BLOCKS),
            Protocol::OpenAiChat
                if (provider == "openrouter" || base.contains("openrouter.ai"))
                    && (model.starts_with("anthropic/") || model.contains("claude")) =>
            {
                Self::explicit(4, CACHE_LOOKBACK_BLOCKS)
            }
            Protocol::OpenAiChat | Protocol::OpenAiResponses | Protocol::Gemini => {
                Self::auto_prefix()
            }
            Protocol::GeminiInteractions | Protocol::Unsupported => Self::none(),
        }
    }

    /// Mark up to `self.max_breakpoints` cacheable blocks within the trailing
    /// `self.lookback_blocks` messages of an OpenAI-chat proxy payload.
    ///
    /// Returns the number of breakpoints added. Existing `cache_control` markers
    /// are counted against `max_breakpoints` and never duplicated.
    pub fn apply_proxy_cache_control(&self, messages: &mut [Value]) -> usize {
        if self.mode != CacheMode::ExplicitBreakpoints
            || self.max_breakpoints == 0
            || self.lookback_blocks == 0
            || messages.is_empty()
        {
            return 0;
        }
        let existing = count_existing_breakpoints(messages);
        let mut remaining = self.max_breakpoints.saturating_sub(existing);
        if remaining == 0 {
            return 0;
        }
        let start = messages.len().saturating_sub(self.lookback_blocks);
        let mut added = 0;
        for message in messages[start..].iter_mut().rev() {
            if remaining == 0 {
                break;
            }
            if mark_message_tail_block(message) {
                remaining -= 1;
                added += 1;
            }
        }
        added
    }
}

fn count_existing_breakpoints(messages: &[Value]) -> usize {
    messages
        .iter()
        .filter_map(|msg| msg.get("content").and_then(Value::as_array))
        .flat_map(|parts| parts.iter())
        .filter(|part| part.get("cache_control").is_some())
        .count()
}

fn mark_message_tail_block(message: &mut Value) -> bool {
    let Some(content) = message.get_mut("content") else {
        return false;
    };
    if let Some(parts) = content.as_array_mut() {
        for part in parts.iter_mut().rev() {
            let Some(obj) = part.as_object_mut() else {
                continue;
            };
            if obj.contains_key("cache_control") {
                return false;
            }
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or_default();
            let cacheable = match kind {
                "text" => obj
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty()),
                "image_url" | "file" | "tool_result" | "tool_use" | "image" | "document" => true,
                _ => false,
            };
            if cacheable {
                obj.insert("cache_control".to_owned(), json!({"type": "ephemeral"}));
                return true;
            }
        }
        return false;
    }
    if let Some(text) = content.as_str()
        && !text.is_empty()
    {
        let owned = text.to_owned();
        *content = Value::Array(vec![json!({
            "type": "text",
            "text": owned,
            "cache_control": {"type": "ephemeral"},
        })]);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_semantics_classifies_routes_and_enforces_lookback_and_budget() {
        assert_eq!(
            CacheSemantics::for_model(
                "anthropic",
                "claude-opus-4-6",
                "",
                Protocol::AnthropicMessages
            ),
            CacheSemantics::explicit(4, CACHE_LOOKBACK_BLOCKS)
        );
        assert_eq!(
            CacheSemantics::for_model(
                "openrouter",
                "anthropic/claude-sonnet-4.5",
                "https://openrouter.ai/api/v1",
                Protocol::OpenAiChat,
            ),
            CacheSemantics::explicit(4, CACHE_LOOKBACK_BLOCKS)
        );
        assert_eq!(
            CacheSemantics::for_model(
                "opendesign",
                "k3.2-flash",
                "https://amr-link.open-design.ai/v1",
                Protocol::OpenAiChat,
            ),
            CacheSemantics::auto_prefix()
        );

        let sem = CacheSemantics::explicit(2, 3);
        let mut messages = vec![
            json!({"role": "user", "content": "oldest"}),
            json!({"role": "assistant", "content": "old"}),
            json!({"role": "user", "content": "recent-1"}),
            json!({"role": "assistant", "content": "recent-2"}),
            json!({"role": "user", "content": [{"type": "text", "text": "latest"}]}),
        ];
        assert_eq!(sem.apply_proxy_cache_control(&mut messages), 2);
        assert_eq!(
            messages[4]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert_eq!(
            messages[3]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert!(messages[2]["content"].is_string());
        assert_eq!(sem.apply_proxy_cache_control(&mut messages), 0);

        // Lookback stops strictly at `lookback_blocks` even when budget remains.
        let mut sparse = vec![
            json!({"role": "user", "content": "outside-window"}),
            json!({"role": "assistant", "content": ""}),
            json!({"role": "user", "content": "inside-window"}),
        ];
        let bounded = CacheSemantics::explicit(4, 2);
        assert_eq!(bounded.apply_proxy_cache_control(&mut sparse), 1);
        assert!(sparse[0]["content"].is_string());
        assert_eq!(
            sparse[2]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
    }
}

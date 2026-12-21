//! Request messages, tool definitions, stream events, and usage accounting.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::ResolvedModel;

/// Conversation role in a provider request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes the field by reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// One piece of message content. Providers map these to their own wire shapes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    /// Base64 image bytes plus MIME type (`image/png`, ...).
    Image {
        media_type: String,
        data: String,
    },
    /// Base64 document bytes (PDF) plus MIME type.
    Document {
        media_type: String,
        data: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
    },
    /// Assistant tool invocation, replayed on subsequent turns.
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    /// Tool result sent back to the provider.
    ToolResult {
        tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        content: String,
        #[serde(default, skip_serializing_if = "is_false")]
        is_error: bool,
    },
}

impl ContentPart {
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        ContentPart::Text { text: value.into() }
    }

    #[must_use]
    pub fn image(media_type: impl Into<String>, data: impl Into<String>) -> Self {
        ContentPart::Image {
            media_type: media_type.into(),
            data: data.into(),
        }
    }

    #[must_use]
    pub fn document(
        media_type: impl Into<String>,
        data: impl Into<String>,
        filename: Option<String>,
    ) -> Self {
        ContentPart::Document {
            media_type: media_type.into(),
            data: data.into(),
            filename,
        }
    }

    #[must_use]
    pub fn tool_call(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        ContentPart::ToolCall {
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    #[must_use]
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: Option<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        ContentPart::ToolResult {
            tool_call_id: tool_call_id.into(),
            name,
            content: content.into(),
            is_error,
        }
    }

    /// Text payload when this part is text, for provider string bodies.
    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            ContentPart::Text { text } => Some(text),
            _ => None,
        }
    }
}

/// One conversation message. Content is kept as parts so images and PDFs survive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: Role,
    pub content: Vec<ContentPart>,
    /// Assistant reasoning text replayed on later turns.
    ///
    /// Providers that accept their own reasoning back (DeepSeek-family
    /// `reasoning_content`, Anthropic thinking blocks, Responses reasoning
    /// items) need it for multi-turn tool loops; a model whose
    /// `compatibility.reasoning_field` names a field reads it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

impl LlmMessage {
    #[must_use]
    pub fn new(role: Role, content: Vec<ContentPart>) -> Self {
        Self {
            role,
            content,
            reasoning: None,
        }
    }

    /// Attach replayed assistant reasoning to this message.
    #[must_use]
    pub fn with_reasoning(mut self, reasoning: impl Into<String>) -> Self {
        let reasoning = reasoning.into();
        if !reasoning.is_empty() {
            self.reasoning = Some(reasoning);
        }
        self
    }

    #[must_use]
    pub fn user(text: impl Into<String>) -> Self {
        Self::new(Role::User, vec![ContentPart::text(text)])
    }

    #[must_use]
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::new(Role::Assistant, vec![ContentPart::text(text)])
    }

    #[must_use]
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        name: Option<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::new(
            Role::Tool,
            vec![ContentPart::tool_result(
                tool_call_id,
                name,
                content,
                is_error,
            )],
        )
    }
}

/// Tool definition sent to the provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl ToolDef {
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
        }
    }
}

/// Per-call timeouts. `header` covers connect + response headers, `chunk` covers one SSE
/// read, and `total` (when set) bounds the whole call including retries.
#[derive(Debug, Clone)]
pub struct Timeouts {
    pub header: Duration,
    pub chunk: Duration,
    pub total: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            header: Duration::from_secs(300),
            chunk: Duration::from_secs(900),
            total: None,
        }
    }
}

impl Timeouts {
    /// Select tiered header/stream timeouts based on reasoning variant/effort.
    ///
    /// Frontier deep reasoning tiers (`max`, `xhigh`) routinely exceed 300 s
    /// TTFT (e.g. Opus `#max` ~338 s), so headers wait up to 600 s instead of
    /// aborting prematurely while `low`/`minimal` stay tight at 120 s.
    #[must_use]
    pub fn for_variant(variant: Option<&str>, thinking_level: Option<&str>) -> Self {
        let tier = variant
            .or(thinking_level)
            .map(str::trim)
            .map(str::to_ascii_lowercase);
        let header_secs = match tier.as_deref() {
            Some("max" | "xhigh") => 600,
            Some("high") => 420,
            Some("low" | "minimal" | "none") => 120,
            _ => 300,
        };
        Self {
            header: Duration::from_secs(header_secs),
            chunk: Duration::from_secs(900),
            total: None,
        }
    }
}

/// Return true when `model` supports every input modality present in `messages`.
///
/// Prevents audio/video requests from falling back onto text+image-only models.
#[must_use]
pub fn model_supports_request_modalities(model: &ResolvedModel, messages: &[LlmMessage]) -> bool {
    let inputs = &model.model.capabilities.input;
    if inputs.is_empty() {
        return true;
    }
    let has = |kind: &str| inputs.iter().any(|entry| entry.eq_ignore_ascii_case(kind));
    for message in messages {
        for part in &message.content {
            let media_type = match part {
                ContentPart::Image { media_type, .. }
                | ContentPart::Document { media_type, .. } => media_type.as_str(),
                ContentPart::Text { .. }
                | ContentPart::ToolCall { .. }
                | ContentPart::ToolResult { .. } => continue,
            };
            let needed = if media_type == "application/pdf" {
                "pdf"
            } else {
                media_type.split('/').next().unwrap_or(media_type)
            };
            match needed {
                "image" if !has("image") => return false,
                "audio" if !has("audio") => return false,
                "video" if !has("video") => return false,
                "pdf" if !has("pdf") && !has("document") => return false,
                _ => {}
            }
        }
    }
    true
}

/// Provider-independent request options.
#[derive(Debug, Clone, Default)]
pub struct LlmOptions {
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_output_tokens: Option<u64>,
    /// Explicit credential. When absent the client checks the provider's env vars.
    pub api_key: Option<String>,
    /// Explicit stored credential identifier (or `"env"`) requested by caller.
    pub credential_id: Option<String>,
    /// Extra request headers. Provider/model/variant overlays are applied first, these last.
    pub headers: BTreeMap<String, String>,
    /// `auto`, `none`, `required`, or a specific tool name.
    pub tool_choice: Option<String>,
    /// Optional session / cache affinity key used for sticky KV-cache routing.
    pub cache_key: Option<String>,
    /// Explicit privacy/retention control (`store: false` sent on Interactions API).
    pub store: Option<bool>,
    /// Maximum allowed reasoning/thinking level (`low`, `medium`, `high`, `xhigh`).
    pub thinking_cap: Option<String>,
    pub timeouts: Option<Timeouts>,
}

/// Fully resolved request handed to [`crate::LlmClient`].
#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub model: ResolvedModel,
    pub system: Vec<String>,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<ToolDef>,
    pub options: LlmOptions,
}

impl LlmRequest {
    #[must_use]
    pub fn new(model: ResolvedModel) -> Self {
        Self {
            model,
            system: Vec::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            options: LlmOptions::default(),
        }
    }
}

/// Token accounting for a provider response.
///
/// `input_tokens` and `output_tokens` are inclusive totals; the cache and reasoning
/// fields are non-overlapping subsets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// USD the endpoint itself reported, when it reports a charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// Provider-reported cost breakdown (e.g., Fireworks `usage.cost_details`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_details: Option<serde_json::Map<String, Value>>,
    /// Number of provider requests that contributed to this usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
}

impl Usage {
    #[must_use]
    pub fn total(&self) -> u64 {
        self.total_tokens
            .unwrap_or_else(|| self.input_tokens.unwrap_or(0) + self.output_tokens.unwrap_or(0))
    }

    /// Output tokens that are not reasoning, clamped at zero.
    #[must_use]
    pub fn visible_output_tokens(&self) -> u64 {
        self.output_tokens
            .unwrap_or(0)
            .saturating_sub(self.reasoning_tokens.unwrap_or(0))
    }
}

/// Typed stream event. Field names follow `docs/17-interfaces.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum LlmEvent {
    StepStart,
    TextStart,
    TextDelta {
        delta: String,
    },
    TextEnd {
        text: String,
    },
    ReasoningDelta {
        delta: String,
    },
    ToolInputStart {
        id: String,
        name: String,
    },
    ToolInputDelta {
        id: String,
        delta: String,
    },
    ToolInputEnd {
        id: String,
        text: String,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    /// Optional routing metadata from HTTP headers (e.g. `x-firerouter-*`) or
    /// routed response bodies (e.g. Nexus Auto `model`).
    ResponseMeta {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        served_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
    },
    Finish {
        reason: String,
        usage: Usage,
    },
    ProviderError {
        message: String,
    },
}

/// Boxed event stream returned by [`crate::LlmClient::stream`].
pub type LlmStream = BoxStream<'static, LlmEvent>;

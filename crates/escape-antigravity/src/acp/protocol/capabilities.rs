use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Implementation name/version pair used by `clientInfo` and `agentInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Implementation {
    /// Programmatic name.
    pub name: String,
    /// Human-readable title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Version string.
    pub version: String,
}

/// One content block: text, media, an embedded resource or a resource link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Plain text or Markdown.
    Text {
        /// The text.
        text: String,
        /// Optional MCP annotations.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        annotations: Option<Value>,
    },
    /// Base64 image data; requires the agent's `image` prompt capability.
    Image {
        /// MIME type.
        #[serde(rename = "mimeType")]
        mime_type: String,
        /// Base64 data.
        data: String,
        /// Optional source URI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    /// Base64 audio data; requires the agent's `audio` prompt capability.
    Audio {
        /// MIME type.
        #[serde(rename = "mimeType")]
        mime_type: String,
        /// Base64 data.
        data: String,
    },
    /// Embedded resource contents.
    Resource {
        /// The resource.
        resource: EmbeddedResource,
    },
    /// A reference to a resource the agent can access.
    ResourceLink {
        /// Resource URI.
        uri: String,
        /// Human-readable name.
        name: String,
        /// MIME type.
        #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        /// Display title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Description.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Size in bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
    },
}

impl ContentBlock {
    /// Convenience constructor for a text block.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            annotations: None,
        }
    }
}

/// Resource contents embedded in a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedResource {
    /// Resource URI.
    pub uri: String,
    /// MIME type.
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Text contents (mutually exclusive with `blob`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Base64 binary contents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// File-system capabilities the client can offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsCapabilities {
    /// `fs/read_text_file` is available.
    pub read_text_file: bool,
    /// `fs/write_text_file` is available.
    pub write_text_file: bool,
}

/// Authentication capabilities the client can offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientAuthCapabilities {
    /// The client can reproduce the agent invocation in a terminal.
    pub terminal: bool,
}

/// Capabilities sent by the client in `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    /// File system methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs: Option<FsCapabilities>,
    /// Terminal methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<bool>,
    /// Authentication methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ClientAuthCapabilities>,
}

/// Parameters of `initialize`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    /// Latest protocol version the client supports.
    pub protocol_version: u32,
    /// Client capabilities.
    pub client_capabilities: ClientCapabilities,
    /// Honest client identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_info: Option<Implementation>,
}

/// One advertised authentication method.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMethod {
    /// Method id passed to `authenticate` when the type is `agent`.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// Description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `agent` (default) or `terminal`.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub method_type: Option<String>,
    /// Arguments for terminal methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Environment for terminal methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<std::collections::BTreeMap<String, String>>,
}

impl AuthMethod {
    /// Whether the method uses the protocol-driven `authenticate` flow.
    #[must_use]
    pub fn is_agent_flow(&self) -> bool {
        self.method_type
            .as_deref()
            .is_none_or(|kind| kind == "agent")
    }
}

/// Prompt content capabilities of the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCapabilities {
    /// Image blocks are accepted.
    #[serde(default)]
    pub image: bool,
    /// Audio blocks are accepted.
    #[serde(default)]
    pub audio: bool,
    /// Embedded resource blocks are accepted.
    #[serde(default)]
    pub embedded_context: bool,
}

/// MCP transports the agent can connect to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCapabilities {
    /// Streamable HTTP.
    #[serde(default)]
    pub http: bool,
    /// Legacy SSE.
    #[serde(default)]
    pub sse: bool,
}

/// Authentication capabilities of the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAuthCapabilities {
    /// `logout` is available when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logout: Option<Value>,
}

/// Optional session methods advertised by the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapabilities {
    /// `session/resume` is available when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<Value>,
    /// `session/close` is available when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close: Option<Value>,
    /// `session/list` is available when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<Value>,
}

/// Capabilities reported by the agent in `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    /// `session/load` is available.
    #[serde(default)]
    pub load_session: bool,
    /// Accepted prompt block types.
    #[serde(default)]
    pub prompt_capabilities: PromptCapabilities,
    /// Supported MCP transports.
    #[serde(default)]
    pub mcp_capabilities: McpCapabilities,
    /// Optional session methods.
    #[serde(default)]
    pub session_capabilities: SessionCapabilities,
    /// Authentication capabilities.
    #[serde(default)]
    pub auth: AgentAuthCapabilities,
    /// Optional extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Value>,
}

impl AgentCapabilities {
    /// Whether history-replaying `session/load` is available.
    #[must_use]
    pub fn can_load_session(&self) -> bool {
        self.load_session
    }

    /// Whether `session/resume` is available.
    #[must_use]
    pub fn can_resume(&self) -> bool {
        self.session_capabilities.resume.is_some()
    }

    /// Whether `session/close` is available.
    #[must_use]
    pub fn can_close(&self) -> bool {
        self.session_capabilities.close.is_some()
    }

    /// Whether `session/list` is available.
    #[must_use]
    pub fn can_list_sessions(&self) -> bool {
        self.session_capabilities.list.is_some()
    }

    /// Whether `_meta.antigravity.systemPrompt.append` is supported.
    #[must_use]
    pub fn can_append_system_prompt(&self) -> bool {
        self.meta
            .as_ref()
            .and_then(|meta| meta.pointer("/antigravity/systemPrompt/append"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// Whether `logout` is available.
    #[must_use]
    pub fn can_logout(&self) -> bool {
        self.auth.logout.is_some()
    }
}

/// Result of `initialize`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    /// Protocol version chosen by the agent.
    pub protocol_version: u32,
    /// Agent capabilities.
    #[serde(default)]
    pub agent_capabilities: AgentCapabilities,
    /// Agent identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_info: Option<Implementation>,
    /// Advertised authentication methods.
    #[serde(default)]
    pub auth_methods: Vec<AuthMethod>,
    /// Implementation-specific extension data (the spec reserves `_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Value>,
}

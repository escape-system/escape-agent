use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ContentBlock;

/// A streamed content chunk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentChunk {
    /// Groups chunks into one message when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// The chunk.
    pub content: ContentBlock,
}

/// Tool call status, preserving unknown values.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ToolCallStatus {
    /// Not started (streaming input or awaiting approval).
    #[default]
    Pending,
    /// Running.
    InProgress,
    /// Finished successfully.
    Completed,
    /// Finished with an error.
    Failed,
    /// A status from a newer protocol revision.
    Unknown(String),
}

impl ToolCallStatus {
    /// Stable wire string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unknown(value) => value,
        }
    }
}

impl Serialize for ToolCallStatus {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ToolCallStatus {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "pending" => Self::Pending,
            "in_progress" => Self::InProgress,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => Self::Unknown(value),
        })
    }
}

/// A file the tool call touched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallLocation {
    /// Absolute path.
    pub path: String,
    /// Optional 1-based line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// A tool call announcement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// Unique id within the session.
    pub tool_call_id: String,
    /// Human-readable title.
    pub title: String,
    /// Programmatic tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Coarse category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Current status.
    #[serde(default)]
    pub status: ToolCallStatus,
    /// Produced content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<Value>>,
    /// Touched locations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolCallLocation>>,
    /// Raw tool input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Raw tool output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    /// Optional extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Value>,
}

/// A partial tool call update.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    /// Id of the tool call being updated.
    pub tool_call_id: String,
    /// New title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// New name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// New status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolCallStatus>,
    /// Replacement content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<Value>>,
    /// Replacement locations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolCallLocation>>,
    /// Replacement raw input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Replacement raw output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_output: Option<Value>,
    /// Optional extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Value>,
}

/// Context-window and cost usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageUpdate {
    /// Tokens currently used in the context window.
    pub used: u64,
    /// Context window size.
    pub size: u64,
    /// Cumulative cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<UsageCost>,
    /// Additional provider/harness token breakdown fields (`outputTokens`,
    /// `reasoningTokens`, `cacheRead`, etc.) forwarded verbatim to turn hooks.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// A cost amount and its unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageCost {
    /// Amount.
    pub amount: f64,
    /// ISO 4217 code or another unit such as `credits`.
    pub currency: String,
}

/// One update inside a `session/update` notification.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionUpdate {
    /// Streamed user message.
    UserMessageChunk(ContentChunk),
    /// Streamed agent message.
    AgentMessageChunk(ContentChunk),
    /// Streamed agent reasoning.
    AgentThoughtChunk(ContentChunk),
    /// New tool call.
    ToolCall(ToolCall),
    /// Tool call progress.
    ToolCallUpdate(ToolCallUpdate),
    /// Execution plan.
    Plan(Value),
    /// Context usage.
    Usage(UsageUpdate),
    /// Live user-facing notice.
    Notice(Value),
    /// Slash command catalog changed.
    AvailableCommands(Value),
    /// Current mode changed.
    Mode(Value),
    /// Configuration option changed.
    ConfigOption(Value),
    /// Session metadata changed.
    Info(Value),
    /// A variant from a newer protocol revision, preserved verbatim.
    Other(Value),
}

impl SessionUpdate {
    /// The `sessionUpdate` discriminator.
    #[must_use]
    pub fn kind(&self) -> &str {
        match self {
            Self::UserMessageChunk(_) => "user_message_chunk",
            Self::AgentMessageChunk(_) => "agent_message_chunk",
            Self::AgentThoughtChunk(_) => "agent_thought_chunk",
            Self::ToolCall(_) => "tool_call",
            Self::ToolCallUpdate(_) => "tool_call_update",
            Self::Plan(_) => "plan",
            Self::Usage(_) => "usage_update",
            Self::Notice(_) => "notice",
            Self::AvailableCommands(_) => "available_commands_update",
            Self::Mode(_) => "current_mode_update",
            Self::ConfigOption(_) => "config_option_update",
            Self::Info(_) => "session_info_update",
            Self::Other(value) => value
                .get("sessionUpdate")
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
        }
    }
}

impl<'de> Deserialize<'de> for SessionUpdate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let kind = value
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::missing_field("sessionUpdate"))?
            .to_owned();
        let parsed = match kind.as_str() {
            "user_message_chunk" => serde_json::from_value(value).map(Self::UserMessageChunk),
            "agent_message_chunk" => serde_json::from_value(value).map(Self::AgentMessageChunk),
            "agent_thought_chunk" => serde_json::from_value(value).map(Self::AgentThoughtChunk),
            "tool_call" => serde_json::from_value(value).map(Self::ToolCall),
            "tool_call_update" => serde_json::from_value(value).map(Self::ToolCallUpdate),
            "plan" => Ok(Self::Plan(value)),
            "usage_update" => serde_json::from_value(value).map(Self::Usage),
            "notice" => Ok(Self::Notice(value)),
            "available_commands_update" => Ok(Self::AvailableCommands(value)),
            "current_mode_update" => Ok(Self::Mode(value)),
            "config_option_update" => Ok(Self::ConfigOption(value)),
            "session_info_update" => Ok(Self::Info(value)),
            _ => Ok(Self::Other(value)),
        };
        parsed.map_err(serde::de::Error::custom)
    }
}

/// Parameters of a `session/update` notification.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUpdateNotification {
    /// Session the update belongs to.
    pub session_id: String,
    /// The update itself.
    pub update: SessionUpdate,
}

/// One selectable permission option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    /// Id returned in the outcome.
    pub option_id: String,
    /// Human-readable label.
    pub name: String,
    /// Open kind string (`allow_once`, `reject_always`, …).
    pub kind: String,
    /// Optional extension metadata (`_meta`, e.g. `agy.security.warning`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Value>,
}

impl PermissionOption {
    /// Whether the option grants permission.
    ///
    /// Unknown kinds are neither allow nor reject, so they are never
    /// auto-approved.
    #[must_use]
    pub fn is_allow(&self) -> bool {
        matches!(self.kind.as_str(), "allow_once" | "allow_always")
    }

    /// Whether the option denies permission.
    #[must_use]
    pub fn is_reject(&self) -> bool {
        matches!(self.kind.as_str(), "reject_once" | "reject_always")
    }
}

/// Parameters of `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionParams {
    /// Session asking for permission.
    pub session_id: String,
    /// Details of the pending tool call.
    pub tool_call: ToolCallUpdate,
    /// Options offered by the agent.
    pub options: Vec<PermissionOption>,
    /// Optional extension metadata (`_meta`).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<Value>,
}

impl RequestPermissionParams {
    /// Preferred option that grants permission (`allow_once` before `allow_always`).
    #[must_use]
    pub fn allow_option(&self) -> Option<&PermissionOption> {
        self.options
            .iter()
            .find(|option| option.kind == "allow_once")
            .or_else(|| {
                self.options
                    .iter()
                    .find(|option| option.kind == "allow_always")
            })
    }

    /// First option that denies permission.
    #[must_use]
    pub fn reject_option(&self) -> Option<&PermissionOption> {
        self.options.iter().find(|option| option.is_reject())
    }

    /// The fail-closed outcome: prefer an explicit reject, else `cancelled`.
    #[must_use]
    pub fn reject_outcome(&self) -> RequestPermissionOutcome {
        match self.reject_option() {
            Some(option) => RequestPermissionOutcome::Selected {
                option_id: option.option_id.clone(),
            },
            None => RequestPermissionOutcome::Cancelled,
        }
    }
}

/// The user's decision on a permission request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RequestPermissionOutcome {
    /// One of the offered options was chosen.
    Selected {
        /// Chosen option id.
        #[serde(rename = "optionId")]
        option_id: String,
    },
    /// The turn was cancelled.
    Cancelled,
}

/// Result of `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestPermissionResult {
    /// The decision.
    pub outcome: RequestPermissionOutcome,
}

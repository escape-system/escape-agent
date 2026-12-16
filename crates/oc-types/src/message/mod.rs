//! `Session.Message.Info`: the transcript message tagged union.
//!
//! Assistant content parts, the tool state machine and all message variants
//! mirror `packages/schema/src/session-message.ts` exactly.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

mod assistant;
mod control;
mod input;
#[cfg(test)]
mod tests;

pub use assistant::{
    AssistantMessage, AssistantPart, AssistantRetry, FinishReason, ReasoningPart, SnapshotInfo,
    TextPart, ToolContent, ToolPart, ToolState,
};
pub use control::{
    AgentSwitchedMessage, CompactionCompleted, CompactionFailed, CompactionMessage,
    CompactionReason, CompactionRunning, CompactionStatus, IdleMessage, LocationSwitchedMessage,
    ModelSwitchedMessage, PreviousLocation,
};
pub use input::{
    PromptAgentAttachment, PromptFileAttachment, PromptFileSource, PromptMention,
    PromptSkillAttachment, ShellExit, ShellMessage, ShellOutput, ShellStatus, SkillMessage,
    SyntheticMessage, SystemMessage, UserMessage,
};

/// Provider-owned replay data (`Session.Message.Native`).
pub type Native = Map<String, Value>;

/// `Session.StructuredError`, the error shape used in messages, tool states
/// and execution events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredError {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<ErrorResponse>,
    #[serde(rename = "retryAfterMs", skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<i64>,
}

/// `Session.StructuredError.response`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub body: String,
}

impl StructuredError {
    #[must_use]
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
            status: None,
            response: None,
            retry_after_ms: None,
        }
    }
}

/// `Session.Message.Info.time` for messages with only a creation stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageTime {
    pub created: i64,
}

/// Creation/completion stamp shared by shells and reasoning parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletedTime {
    pub created: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// Assistant message timing: request start, response stream end, settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantTime {
    pub created: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streamed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_ended: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// Tool part timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTime {
    pub created: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ran: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<i64>,
}

/// A transcript message, flattened with its `type` discriminator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Message {
    pub body: MessageBody,
}

impl Message {
    /// The exact wire discriminator of this message.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        self.body.kind()
    }
}

impl From<MessageBody> for Message {
    fn from(body: MessageBody) -> Self {
        Self { body }
    }
}

/// `Session.Message.Info`, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum MessageBody {
    #[serde(rename = "agent-switched")]
    AgentSelected(AgentSwitchedMessage),
    #[serde(rename = "model-switched")]
    ModelSelected(ModelSwitchedMessage),
    #[serde(rename = "location-switched")]
    LocationSelected(LocationSwitchedMessage),
    #[serde(rename = "user")]
    User(UserMessage),
    #[serde(rename = "synthetic")]
    Synthetic(SyntheticMessage),
    #[serde(rename = "system")]
    System(SystemMessage),
    #[serde(rename = "skill")]
    Skill(SkillMessage),
    #[serde(rename = "shell")]
    Shell(ShellMessage),
    #[serde(rename = "assistant")]
    Assistant(Box<AssistantMessage>),
    #[serde(rename = "compaction")]
    Compaction(CompactionMessage),
    #[serde(rename = "idle")]
    Idle(IdleMessage),
}

impl MessageBody {
    /// The exact wire discriminator of this message body.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AgentSelected(_) => "agent-switched",
            Self::ModelSelected(_) => "model-switched",
            Self::LocationSelected(_) => "location-switched",
            Self::User(_) => "user",
            Self::Synthetic(_) => "synthetic",
            Self::System(_) => "system",
            Self::Skill(_) => "skill",
            Self::Shell(_) => "shell",
            Self::Assistant(_) => "assistant",
            Self::Compaction(_) => "compaction",
            Self::Idle(_) => "idle",
        }
    }
}

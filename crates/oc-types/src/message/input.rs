//! Prompt attachments, user/system/skill inputs, and shell transcript messages.

use serde::{Deserialize, Serialize};

use super::{CompletedTime, MessageTime};
use crate::id::MessageId;
use crate::session::Metadata;

/// `Prompt.FileAttachment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptFileAttachment {
    pub data: String,
    pub mime: String,
    pub source: PromptFileSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention: Option<PromptMention>,
}

/// `Prompt.FileSource`, tagged by `type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PromptFileSource {
    #[serde(rename = "inline")]
    Inline {},
    #[serde(rename = "uri")]
    Uri { uri: String },
}

/// `Prompt.Mention`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptMention {
    pub start: i64,
    pub end: i64,
    pub text: String,
}

/// `Prompt.AgentAttachment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAgentAttachment {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention: Option<PromptMention>,
}

/// `Prompt.SkillAttachment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSkillAttachment {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention: Option<PromptMention>,
}

/// `Session.Message.User`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<PromptFileAttachment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<PromptAgentAttachment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<PromptSkillAttachment>>,
}

/// `Session.Message.Synthetic`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyntheticMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `Session.Message.System`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `Session.Message.Skill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub skill: String,
    pub name: String,
    pub text: String,
}

/// `Shell.Status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellStatus {
    Running,
    Exited,
    Timeout,
    Killed,
}

/// A shell exit value: a number, or one of the JS `Infinity`/`NaN` strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ShellExit {
    Code(i64),
    Special(String),
}

/// `Shell.Output`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellOutput {
    pub output: String,
    pub cursor: i64,
    pub size: i64,
    pub truncated: bool,
}

/// `Session.Message.Shell`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: CompletedTime,
    #[serde(rename = "shellID")]
    pub shell_id: String,
    pub command: String,
    pub status: ShellStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<ShellExit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<ShellOutput>,
}

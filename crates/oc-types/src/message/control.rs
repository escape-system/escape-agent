//! Control, switch, compaction, and idle transcript message variants.

use serde::{Deserialize, Serialize};

use super::{MessageTime, Native, StructuredError};
use crate::id::{MessageId, ProjectId};
use crate::session::{Metadata, ModelRef, SessionLocation, SessionOutcome, Tokens};

/// `Session.Message.AgentSelected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSwitchedMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

/// `Session.Message.ModelSelected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSwitchedMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub model: ModelRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ModelRef>,
}

/// `Session.Message.LocationSwitched.previous`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousLocation {
    pub location: SessionLocation,
    #[serde(rename = "projectID", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
}

/// `Session.Message.LocationSwitched`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationSwitchedMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub location: SessionLocation,
    #[serde(rename = "projectID", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousLocation>,
}

/// `Compaction.Reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionReason {
    Auto,
    Manual,
}

/// `Session.Message.Compaction.Running`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionRunning {
    pub reason: CompactionReason,
    pub summary: String,
}

/// `Session.Message.Compaction.Completed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionCompleted {
    pub reason: CompactionReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    pub summary: String,
    #[serde(
        default,
        skip_serializing_if = "crate::serde_helpers::is_none_or_non_finite",
        serialize_with = "crate::serde_helpers::serialize_finite_opt_f64"
    )]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
}

/// `Session.Message.Compaction.Failed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionFailed {
    pub reason: CompactionReason,
    pub error: StructuredError,
    #[serde(
        default,
        skip_serializing_if = "crate::serde_helpers::is_none_or_non_finite",
        serialize_with = "crate::serde_helpers::serialize_finite_opt_f64"
    )]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
}

/// `Session.Message.Compaction` status union, tagged by `status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum CompactionStatus {
    Running(CompactionRunning),
    Completed(CompactionCompleted),
    Failed(CompactionFailed),
}

/// `Session.Message.Compaction`: the shared message base plus its status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    #[serde(flatten)]
    pub status: CompactionStatus,
}

/// `Session.Message.Idle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleMessage {
    pub id: MessageId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub time: MessageTime,
    pub outcome: SessionOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<StructuredError>,
}

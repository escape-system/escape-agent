//! Compaction and inbox payloads.

use serde::{Deserialize, Serialize};

use crate::id::{MessageId, SessionId};
use crate::inbox::{Delivery, InboxItem};
use crate::message::{Native, StructuredError};
use crate::session::{ModelRef, Tokens};

use super::EventPayload;

mod level;
#[cfg(test)]
mod tests;

pub use level::{CompactionCommandArgs, CompactionLevel};

/// Why a compaction was started or suggested.
///
/// The wire literal is the true cause; it never collapses distinct causes into
/// `auto`. `reason` stays on the events for upstream compatibility, while
/// `trigger` explains the decision to the user. [`Self::from_reason`] maps the
/// legacy reason strings a caller still holds to their trigger; `auto` yields
/// `None` because it is exactly the collapsed value this enum replaces, so the
/// caller must supply the real cause instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionTrigger {
    /// The configured context ceiling was reached.
    Guard,
    /// The provider rejected a request as too large.
    Overflow,
    /// A user or model request.
    Manual,
    /// An observer suggestion.
    Observer,
    /// A `/compress`-style command.
    Command,
}

impl CompactionTrigger {
    /// Parse a legacy compaction `reason` into its true trigger.
    ///
    /// `auto` is not a cause and yields `None`; so does any unknown string.
    #[must_use]
    pub fn from_reason(reason: &str) -> Option<Self> {
        match reason {
            "guard" => Some(Self::Guard),
            "overflow" => Some(Self::Overflow),
            "manual" => Some(Self::Manual),
            "observer" => Some(Self::Observer),
            "command" => Some(Self::Command),
            _ => None,
        }
    }
}

/// `session.compaction.started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionStarted {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub reason: String,
    #[serde(rename = "inputID", skip_serializing_if = "Option::is_none")]
    pub input_id: Option<MessageId>,
    /// Inbox row that requested/admitted this compaction, when there is one.
    #[serde(rename = "inboxID", skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<MessageId>,
    /// The true cause of this compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
    /// Token estimate that crossed the trigger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate_tokens: Option<u64>,
    /// The trigger threshold in force.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_tokens: Option<u64>,
    /// The configured hard ceiling, when one is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceiling_tokens: Option<u64>,
}

impl_event_payload!(
    SessionCompactionStarted,
    "session.compaction.started",
    true,
    1
);

/// `session.compaction.ended`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionEnded {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub reason: String,
    #[serde(rename = "inputID", skip_serializing_if = "Option::is_none")]
    pub input_id: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    pub text: String,
    #[serde(
        default,
        skip_serializing_if = "crate::serde_helpers::is_none_or_non_finite",
        serialize_with = "crate::serde_helpers::serialize_finite_opt_f64"
    )]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Inbox row that requested/admitted this compaction, when there is one.
    #[serde(rename = "inboxID", skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<MessageId>,
    /// The true cause of this compaction (mirrors `session.compaction.started`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
    /// Token estimate before the compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_tokens: Option<u64>,
    /// Token estimate after the compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_tokens: Option<u64>,
}

impl_event_payload!(SessionCompactionEnded, "session.compaction.ended", true, 1);

/// `session.compaction.delta` (ephemeral progress while a compaction stream runs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionDelta {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inputID", skip_serializing_if = "Option::is_none")]
    pub input_id: Option<MessageId>,
    pub text: String,
}

impl_event_payload!(SessionCompactionDelta, "session.compaction.delta", false, 1);

/// `session.compaction.failed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionFailed {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub reason: String,
    pub error: StructuredError,
    #[serde(rename = "inputID", skip_serializing_if = "Option::is_none")]
    pub input_id: Option<MessageId>,
    #[serde(
        default,
        skip_serializing_if = "crate::serde_helpers::is_none_or_non_finite",
        serialize_with = "crate::serde_helpers::serialize_finite_opt_f64"
    )]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Inbox row that requested/admitted this compaction, when there is one.
    #[serde(rename = "inboxID", skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<MessageId>,
    /// The true cause of this compaction (mirrors `session.compaction.started`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
}

impl_event_payload!(
    SessionCompactionFailed,
    "session.compaction.failed",
    true,
    1
);

/// `session.compaction.suggested` — a durable advisory that a compaction is
/// worth requesting, emitted before an observer suggestion enters the inbox.
///
/// It is durable so a reloading client can still show the advisory row (and
/// its "Compact now" action) instead of only learning about it from a transient
/// toast. The row is advisory: it neither reserves a turn nor consumes tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionSuggested {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub trigger: CompactionTrigger,
    pub estimate_tokens: u64,
    pub trigger_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceiling_tokens: Option<u64>,
}

impl_event_payload!(
    SessionCompactionSuggested,
    "session.compaction.suggested",
    true,
    1
);

/// `session.inbox.enqueued`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxEnqueued {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
    pub item: InboxItem,
}

impl_event_payload!(SessionInboxEnqueued, "session.inbox.enqueued", true, 1);

/// `session.inbox.delivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxDelivered {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
}

impl_event_payload!(SessionInboxDelivered, "session.inbox.delivered", true, 1);

/// `session.inbox.cancelled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxCancelled {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
}

impl_event_payload!(SessionInboxCancelled, "session.inbox.cancelled", true, 1);

/// `session.inbox.delivery.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxDeliveryChanged {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
    pub delivery: Delivery,
}

impl_event_payload!(
    SessionInboxDeliveryChanged,
    "session.inbox.delivery.changed",
    true,
    1
);

//! Typed `data` payloads for the phase-1 durable/ephemeral session events.
//!
//! The [`EventEnvelope`] keeps `data` as [`serde_json::Value`] on the
//! wire; each payload below serializes to exactly that value and can build an
//! envelope through [`EventPayload::into_envelope`].

use serde::Serialize;
use serde_json::Value;

use crate::event::EventEnvelope;
use crate::location::EventLocation;

/// Static metadata shared by every typed event payload.
pub trait EventPayload: Serialize {
    /// Exact `type` string of the event envelope.
    const TYPE: &'static str;
    /// Whether the event is persisted in the durable session log.
    const DURABLE: bool;
    /// Durable schema version; 1 unless upstream bumped it.
    const VERSION: u32;

    /// The wire `data` object.
    fn data(&self) -> Value {
        serde_json::to_value(self).expect("event payload is JSON-serializable")
    }

    /// Build a non-durable envelope carrying this payload.
    #[must_use]
    fn into_envelope(self, location: Option<EventLocation>) -> EventEnvelope
    where
        Self: Sized,
    {
        let data = serde_json::to_value(&self).expect("event payload is JSON-serializable");
        let mut envelope = EventEnvelope::now(Self::TYPE, data);
        envelope.location = location;
        envelope
    }
}

macro_rules! impl_event_payload {
    ($name:ty, $wire:literal, $durable:literal, $version:literal) => {
        impl EventPayload for $name {
            const TYPE: &'static str = $wire;
            const DURABLE: bool = $durable;
            const VERSION: u32 = $version;
        }
    };
}

/// `idle_reason` prefix used when a turn stopped because its step budget ran out.
pub const STEP_LIMIT_PREFIX: &str = "step limit reached after ";

/// Render the canonical step-limit reason.
#[must_use]
pub fn step_limit_reason(steps: u64) -> String {
    format!("{STEP_LIMIT_PREFIX}{steps} steps")
}

/// Parse a step count back out of an `idle_reason` produced by
/// [`step_limit_reason`].
///
/// Strict: the whole string must be that exact shape — the prefix, a plain
/// decimal `u64` and the ` steps` suffix. Anything else (a wrong prefix, a
/// trailing sentence, a non-digit count or an out-of-range number) is not a
/// step-limit reason and yields `None`.
#[must_use]
pub fn parse_step_limit(reason: &str) -> Option<u64> {
    let digits = reason
        .strip_prefix(STEP_LIMIT_PREFIX)?
        .strip_suffix(" steps")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

mod automation;
mod checkpoint;
mod compaction;
mod deploy;
mod lifecycle;
mod message;
mod meta;
mod mission;
mod mutation;
mod plan;
mod policy;
mod request;
mod step;
mod trace;
mod verification;
mod wait;

pub use automation::{AutomationFired, AutomationUpdated};
pub use checkpoint::CheckpointCreated;
pub use compaction::{
    CompactionCommandArgs, CompactionLevel, CompactionTrigger, SessionCompactionDelta,
    SessionCompactionEnded, SessionCompactionFailed, SessionCompactionStarted,
    SessionCompactionSuggested, SessionInboxCancelled, SessionInboxDelivered,
    SessionInboxDeliveryChanged, SessionInboxEnqueued,
};
pub use deploy::DeployPhasePayload;
pub use lifecycle::{
    InterruptReason, SessionArchived, SessionCreated, SessionDeleted, SessionExecutionFailed,
    SessionExecutionInterrupted, SessionExecutionStarted, SessionExecutionStepLimit,
    SessionExecutionSucceeded, SessionMoved, SessionRenamed, SessionUnarchived, SessionViewed,
};
pub use message::{
    SessionReasoningDelta, SessionReasoningEnded, SessionReasoningStarted, SessionTextDelta,
    SessionTextEnded, SessionTextStarted,
};
pub use meta::{
    SessionAgentSelected, SessionMetadataUpdated, SessionModelFallback, SessionModelSelected,
    SessionPermissions, SessionRetryScheduled, SessionSynthetic,
};
pub use mission::{
    MissionBudgetUpdated, MissionCapabilityDelegated, MissionCapabilityUpdated,
    MissionConstraintsUpdated, MissionCreated, MissionGoalUpdated, MissionStatusChanged,
};
pub use mutation::MutationRecorded;
pub use plan::{PlanNodeStatusChanged, PlanNodeUpserted};
pub use policy::PolicyDenied;
pub use request::{
    RequestInjection, SequenceDigest, SessionRequestEnvelope, canonical_message, digest,
    digest_sequence,
};
pub use step::{
    SessionIdle, SessionStatusUpdated, SessionStepEnded, SessionStepFailed, SessionStepStarted,
    SessionStepStreamEnded, SessionStepStreamed, SessionUsageUpdated,
};
pub use trace::{
    SessionToolCalled, SessionToolFailed, SessionToolInputDelta, SessionToolInputEnded,
    SessionToolInputStarted, SessionToolProgress, SessionToolSuccess,
};
pub use verification::{
    VerificationNudge, VerificationQueued, VerificationRecorded, VerificationStarted,
};
pub use wait::{
    SessionWaitUpdated, WaitBackgroundRequested, WaitDetached, WaitRegistered, WaitSettled,
};

#[cfg(test)]
mod tests {
    include!("tests_events.rs");
    include!("tests_runtime.rs");
}

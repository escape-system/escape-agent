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
    use super::*;
    use crate::id::{CheckpointId, MessageId, ProjectId, SessionId, VerificationId, WaitId};
    use crate::message::ToolContent;
    use crate::session::SessionLocation;

    #[test]
    fn session_created_envelope_matches_wire_shape() {
        let payload = SessionCreated {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            project_id: ProjectId::from_wire("prj_0123456789abABCDEFGHIJKLMN"),
            location: SessionLocation::new("/work"),
            subpath: None,
            parent_id: None,
            slug: "swift-river".to_owned(),
            title: None,
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            version: "2.2.0".to_owned(),
        };
        let envelope = payload.into_envelope(Some(EventLocation {
            directory: "/work".to_owned(),
        }));
        let json = serde_json::to_value(&envelope).unwrap();
        assert_eq!(json["type"], "session.created");
        assert_eq!(
            json["data"],
            serde_json::json!({
                "sessionID": "ses_0123456789abABCDEFGHIJKLMN",
                "projectID": "prj_0123456789abABCDEFGHIJKLMN",
                "location": {"directory": "/work"},
                "slug": "swift-river",
                "version": "2.2.0"
            })
        );
        assert_eq!(json["location"], serde_json::json!({"directory": "/work"}));
        assert!(
            !serde_json::to_string(&envelope).unwrap().contains("null"),
            "optional payload fields must be omitted"
        );
        assert_eq!(<SessionCreated as EventPayload>::TYPE, "session.created");
        const { assert!(<SessionCreated as EventPayload>::DURABLE) };
        assert_eq!(<SessionCreated as EventPayload>::VERSION, 1);
    }

    #[test]
    fn tool_success_payload_omits_optionals() {
        let payload = SessionToolSuccess {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            assistant_message_id: MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN"),
            id: "call_1".to_owned(),
            content: vec![ToolContent::Text {
                text: "ok".to_owned(),
            }],
            metadata: None,
            executed: true,
            native: None,
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_0123456789abABCDEFGHIJKLMN",
                "assistantMessageID": "msg_0123456789abABCDEFGHIJKLMN",
                "id": "call_1",
                "content": [{"type": "text", "text": "ok"}],
                "executed": true
            })
        );
        assert_eq!(<SessionToolSuccess as EventPayload>::VERSION, 2);
        assert!(!data.to_string().contains("null"));
    }

    #[test]
    fn every_payload_reports_an_exact_type() {
        macro_rules! check {
            ($ty:ty, $wire:literal, $durable:literal) => {{
                assert_eq!(<$ty as EventPayload>::TYPE, $wire);
                assert_eq!(<$ty as EventPayload>::DURABLE, $durable);
                assert!($wire.starts_with("session."));
            }};
        }
        check!(SessionCreated, "session.created", true);
        check!(SessionRenamed, "session.renamed", true);
        check!(SessionDeleted, "session.deleted", true);
        check!(SessionExecutionStarted, "session.execution.started", true);
        check!(
            SessionExecutionStepLimit,
            "session.execution.step_limit",
            true
        );
        check!(
            SessionExecutionSucceeded,
            "session.execution.succeeded",
            true
        );
        check!(SessionExecutionFailed, "session.execution.failed", true);
        check!(
            SessionExecutionInterrupted,
            "session.execution.interrupted",
            true
        );
        check!(SessionCompactionStarted, "session.compaction.started", true);
        check!(SessionCompactionEnded, "session.compaction.ended", true);
        check!(SessionCompactionFailed, "session.compaction.failed", true);
        check!(
            SessionCompactionSuggested,
            "session.compaction.suggested",
            true
        );
        check!(SessionInboxEnqueued, "session.inbox.enqueued", true);
        check!(SessionInboxDelivered, "session.inbox.delivered", true);
        check!(SessionInboxCancelled, "session.inbox.cancelled", true);
        check!(
            SessionInboxDeliveryChanged,
            "session.inbox.delivery.changed",
            true
        );
        check!(SessionAgentSelected, "session.agent.selected", true);
        check!(SessionModelSelected, "session.model.selected", true);
        check!(SessionModelFallback, "session.model.fallback", true);
        check!(SessionMetadataUpdated, "session.metadata.updated", true);
        check!(SessionPermissions, "session.permissions", true);
        check!(SessionRetryScheduled, "session.retry.scheduled", true);
        check!(SessionArchived, "session.archived", true);
        check!(SessionUnarchived, "session.unarchived", true);
        check!(SessionMoved, "session.moved", true);
        check!(SessionViewed, "session.viewed", true);
        check!(SessionSynthetic, "session.synthetic", true);
        check!(SessionTextStarted, "session.text.started", true);
        check!(SessionTextDelta, "session.text.delta", false);
        check!(SessionTextEnded, "session.text.ended", true);
        check!(SessionReasoningStarted, "session.reasoning.started", true);
        check!(SessionReasoningDelta, "session.reasoning.delta", false);
        check!(SessionReasoningEnded, "session.reasoning.ended", true);
        check!(SessionToolInputStarted, "session.tool.input.started", true);
        check!(SessionToolInputDelta, "session.tool.input.delta", false);
        check!(SessionToolInputEnded, "session.tool.input.ended", true);
        check!(SessionToolCalled, "session.tool.called", true);
        check!(SessionToolProgress, "session.tool.progress", false);
        check!(SessionToolSuccess, "session.tool.success", true);
        check!(SessionToolFailed, "session.tool.failed", true);
        check!(SessionStepStarted, "session.step.started", true);
        check!(SessionStepStreamed, "session.step.streamed", true);
        check!(SessionStepStreamEnded, "session.step.stream_ended", true);
        check!(SessionStepEnded, "session.step.ended", true);
        check!(SessionStepFailed, "session.step.failed", true);
        check!(SessionRequestEnvelope, "session.request.envelope", true);
        check!(SessionStatusUpdated, "session.status", false);
        check!(SessionIdle, "session.idle", false);
        check!(SessionUsageUpdated, "session.usage.updated", false);
        check!(SessionWaitUpdated, "session.wait.updated", false);
    }

    #[test]
    fn mission_runtime_payloads_report_exact_types_and_durability() {
        macro_rules! check {
            ($ty:ty, $wire:literal, $durable:literal) => {{
                assert_eq!(<$ty as EventPayload>::TYPE, $wire);
                assert_eq!(<$ty as EventPayload>::DURABLE, $durable);
                assert_eq!(<$ty as EventPayload>::VERSION, 1);
            }};
        }
        check!(SessionWaitUpdated, "session.wait.updated", false);
        check!(PolicyDenied, "policy.denied", true);
        check!(VerificationRecorded, "verification.recorded", true);
        check!(VerificationNudge, "verification.nudge", true);
        check!(VerificationQueued, "verification.queued", true);
        check!(VerificationStarted, "verification.started", true);
        check!(CheckpointCreated, "checkpoint.created", true);
        check!(MutationRecorded, "mutation.recorded", true);
        check!(WaitRegistered, "wait.registered", false);
        check!(WaitDetached, "wait.detached", false);
        check!(WaitSettled, "wait.settled", false);
        check!(WaitBackgroundRequested, "wait.background_requested", false);
        check!(MissionCreated, "mission.created", false);
        check!(MissionStatusChanged, "mission.status.changed", false);
        check!(MissionGoalUpdated, "mission.goal.updated", false);
        check!(
            MissionConstraintsUpdated,
            "mission.constraints.updated",
            false
        );
        check!(
            MissionCapabilityUpdated,
            "mission.capability.updated",
            false
        );
        check!(
            MissionCapabilityDelegated,
            "mission.capability.delegated",
            false
        );
        check!(MissionBudgetUpdated, "mission.budget.updated", false);
        check!(PlanNodeUpserted, "plan.node.upserted", false);
        check!(PlanNodeStatusChanged, "plan.node.status.changed", false);
    }

    #[test]
    fn wait_updated_payload_matches_the_wire_shape() {
        use crate::wait::{WaitInfo, WaitKind, WaitStatus};

        let payload = SessionWaitUpdated {
            session_id: "ses_1".to_owned(),
            wait: WaitInfo {
                id: WaitId::from_wire("wait_01H"),
                session_id: "ses_1".to_owned(),
                tool_call_id: "call_1".to_owned(),
                kind: WaitKind::Shell,
                target_id: "job_1".to_owned(),
                can_background: true,
                status: WaitStatus::Foreground,
                created: 1_760_000_000_000,
                detached: None,
                settled: None,
                reason: None,
            },
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_1",
                "wait": {
                    "id": "wait_01H",
                    "sessionID": "ses_1",
                    "toolCallID": "call_1",
                    "kind": "shell",
                    "targetID": "job_1",
                    "canBackground": true,
                    "status": "foreground",
                    "created": 1_760_000_000_000_i64
                }
            })
        );
        assert!(!data.to_string().contains("null"));
        let parsed: SessionWaitUpdated = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);
    }

    #[test]
    fn policy_denied_payload_matches_the_wire_shape() {
        use crate::policy::PolicyAlternative;

        let payload = PolicyDenied {
            session_id: "ses_1".to_owned(),
            assistant_message_id: Some("msg_1".to_owned()),
            tool_call_id: Some("call_1".to_owned()),
            tool: "write".to_owned(),
            action: "fs.write".to_owned(),
            resource: "src/lib.rs".to_owned(),
            reason_code: "complex_side_effect_denied".to_owned(),
            alternative: PolicyAlternative::delegate("organizer", "Delegate the edit to a worker."),
            message: "Direct edits are restricted at Complex Level 2+.".to_owned(),
            source: "complex".to_owned(),
            mission_id: None,
        };
        let data = payload.data();
        assert_eq!(data["sessionID"], "ses_1");
        assert_eq!(data["assistantMessageID"], "msg_1");
        assert_eq!(data["toolCallID"], "call_1");
        assert_eq!(data["tool"], "write");
        assert_eq!(data["action"], "fs.write");
        assert_eq!(data["resource"], "src/lib.rs");
        assert_eq!(data["reasonCode"], "complex_side_effect_denied");
        assert_eq!(
            data["alternative"],
            serde_json::json!({
                "kind": "delegate",
                "description": "Delegate the edit to a worker.",
                "agent": "organizer"
            })
        );
        assert_eq!(data["source"], "complex");
        assert!(data.get("missionID").is_none());
        assert!(!data.to_string().contains("null"));
        let parsed: PolicyDenied = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);

        let minimal = PolicyDenied {
            assistant_message_id: None,
            tool_call_id: None,
            mission_id: Some("mis_1".to_owned()),
            ..payload
        };
        let data = minimal.data();
        assert!(data.get("assistantMessageID").is_none());
        assert!(data.get("toolCallID").is_none());
        assert_eq!(data["missionID"], "mis_1");
        assert!(!data.to_string().contains("null"));
    }

    #[test]
    fn verification_payloads_match_the_wire_shape() {
        use crate::verification::{VerifyScope, VerifyStatus};

        let payload = VerificationRecorded {
            session_id: "ses_1".to_owned(),
            id: VerificationId::from_wire("ver_01H"),
            repo_root: "/work/repo".to_owned(),
            snapshot_hash: "sha256:abc".to_owned(),
            scope: VerifyScope::Subtree,
            paths: Some(vec!["src".to_owned()]),
            command: "cargo test -p demo".to_owned(),
            recipe_id: Some("verify-unit".to_owned()),
            job_id: Some("job_1".to_owned()),
            tool_call_id: Some("call_1".to_owned()),
            source: "job".to_owned(),
            status: VerifyStatus::Passed,
            exit_code: Some(0),
            duration_ms: Some(1250),
            failure_signature: None,
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_1",
                "id": "ver_01H",
                "repoRoot": "/work/repo",
                "snapshotHash": "sha256:abc",
                "scope": "subtree",
                "paths": ["src"],
                "command": "cargo test -p demo",
                "recipeID": "verify-unit",
                "jobID": "job_1",
                "toolCallID": "call_1",
                "source": "job",
                "status": "passed",
                "exitCode": 0,
                "durationMs": 1250
            })
        );
        assert!(!data.to_string().contains("null"));
        let parsed: VerificationRecorded = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);

        let failed = VerificationRecorded {
            paths: None,
            recipe_id: None,
            job_id: None,
            tool_call_id: None,
            scope: VerifyScope::Root,
            status: VerifyStatus::Failed,
            exit_code: Some(101),
            duration_ms: None,
            failure_signature: Some("test failed".to_owned()),
            ..payload
        };
        let failed_data = failed.data();
        assert_eq!(failed_data["scope"], "root");
        assert_eq!(failed_data["status"], "failed");
        assert_eq!(failed_data["exitCode"], 101);
        assert_eq!(failed_data["failureSignature"], "test failed");
        for omitted in ["paths", "recipeID", "jobID", "toolCallID", "durationMs"] {
            assert!(failed_data.get(omitted).is_none(), "{omitted} omitted");
        }

        let nudge = VerificationNudge {
            session_id: "ses_1".to_owned(),
            repo_root: "/work/repo".to_owned(),
            snapshot_hash: "sha256:abc".to_owned(),
            blocker_key: "failed:cargo-test".to_owned(),
            count: 2,
        };
        assert_eq!(
            nudge.data(),
            serde_json::json!({
                "sessionID": "ses_1",
                "repoRoot": "/work/repo",
                "snapshotHash": "sha256:abc",
                "blockerKey": "failed:cargo-test",
                "count": 2
            })
        );
    }

    #[test]
    fn checkpoint_created_payload_matches_the_wire_shape() {
        let payload = CheckpointCreated {
            session_id: "ses_1".to_owned(),
            checkpoint_id: CheckpointId::from_wire("chk_01H"),
            mission_id: Some("mis_1".to_owned()),
            trigger: "observer.repair".to_owned(),
            step: Some(7),
            state: serde_json::json!({"schemaVersion": 1, "lastCommittedStep": 7}),
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_1",
                "checkpointID": "chk_01H",
                "missionID": "mis_1",
                "trigger": "observer.repair",
                "step": 7,
                "state": {"schemaVersion": 1, "lastCommittedStep": 7}
            })
        );
        let parsed: CheckpointCreated = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);

        let minimal = CheckpointCreated {
            mission_id: None,
            step: None,
            state: serde_json::json!({}),
            ..payload
        };
        let data = minimal.data();
        assert!(data.get("missionID").is_none());
        assert!(data.get("step").is_none());
        assert_eq!(data["state"], serde_json::json!({}));
        assert!(!data.to_string().contains("null"));
    }

    #[test]
    fn mutation_recorded_payload_matches_the_wire_shape() {
        let payload = MutationRecorded {
            session_id: "ses_1".to_owned(),
            actor_session_id: Some("ses_2".to_owned()),
            tool_call_id: Some("call_1".to_owned()),
            tool: "write".to_owned(),
            action: "fs.write".to_owned(),
            repo_root: "/work/repo".to_owned(),
            snapshot_hash: "sha256:abc".to_owned(),
            files: vec!["src/lib.rs".to_owned()],
            mission_id: None,
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_1",
                "actorSessionID": "ses_2",
                "toolCallID": "call_1",
                "tool": "write",
                "action": "fs.write",
                "repoRoot": "/work/repo",
                "snapshotHash": "sha256:abc",
                "files": ["src/lib.rs"]
            })
        );
        assert!(data.get("missionID").is_none());
        assert!(!data.to_string().contains("null"));
        let parsed: MutationRecorded = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);

        let minimal = MutationRecorded {
            actor_session_id: None,
            tool_call_id: None,
            mission_id: Some("mis_1".to_owned()),
            ..payload
        };
        let data = minimal.data();
        assert!(data.get("actorSessionID").is_none());
        assert!(data.get("toolCallID").is_none());
        assert_eq!(data["missionID"], "mis_1");
        assert!(!data.to_string().contains("null"));
    }

    #[test]
    fn model_fallback_payload_matches_the_wire_shape() {
        use crate::session::ModelRef;

        let payload = SessionModelFallback {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            from: ModelRef::new("google", "gemini-3-pro"),
            to: ModelRef::new("opencode-go", "glm-5.3-flash"),
            kind: "empty_response".to_owned(),
            attempt: None,
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_0123456789abABCDEFGHIJKLMN",
                "from": {"providerID": "google", "id": "gemini-3-pro"},
                "to": {"providerID": "opencode-go", "id": "glm-5.3-flash"},
                "kind": "empty_response"
            }),
            "an unknown attempt is omitted, not null"
        );
        assert!(!data.to_string().contains("null"));
        assert_eq!(
            <SessionModelFallback as EventPayload>::TYPE,
            "session.model.fallback"
        );
        assert_eq!(<SessionModelFallback as EventPayload>::VERSION, 1);
        const { assert!(<SessionModelFallback as EventPayload>::DURABLE) };

        let with_attempt = SessionModelFallback {
            attempt: Some(2),
            ..payload
        };
        assert_eq!(with_attempt.data()["attempt"], 2);
        let round_trip: SessionModelFallback =
            serde_json::from_value(with_attempt.data()).expect("decodes");
        assert_eq!(round_trip, with_attempt);
    }

    #[test]
    fn status_payload_round_trips() {
        let fixture = serde_json::json!({
            "sessionID": "ses_0123456789abABCDEFGHIJKLMN",
            "status": {"type": "busy"}
        });
        let parsed: SessionStatusUpdated = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), fixture);
    }

    #[test]
    fn retry_scheduled_payload_matches_wire_shape() {
        let payload = SessionRetryScheduled {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            assistant_message_id: MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN"),
            attempt: 2,
            at: 1_700_000_005_000,
            error: crate::message::StructuredError::new("ProviderTransportError", "HTTP 503"),
        };
        let data = payload.data();
        assert_eq!(data["sessionID"], "ses_0123456789abABCDEFGHIJKLMN");
        assert_eq!(data["assistantMessageID"], "msg_0123456789abABCDEFGHIJKLMN");
        assert_eq!(data["attempt"], 2);
        assert_eq!(data["at"], 1_700_000_005_000_i64);
        assert_eq!(data["error"]["message"], "HTTP 503");
        let parsed: SessionRetryScheduled = serde_json::from_value(data).unwrap();
        assert_eq!(parsed, payload);
    }

    #[test]
    fn step_limit_reason_round_trips_and_parses_strictly() {
        for steps in [0, 7, u64::MAX] {
            let reason = step_limit_reason(steps);
            assert_eq!(reason, format!("step limit reached after {steps} steps"));
            assert_eq!(parse_step_limit(&reason), Some(steps));
        }
        assert_eq!(
            parse_step_limit("step limit reached after 0 steps"),
            Some(0)
        );
        assert_eq!(parse_step_limit("timeout after 5 steps"), None);
        assert_eq!(
            parse_step_limit("step limit reached after 7 steps and more"),
            None
        );
        assert_eq!(
            parse_step_limit("step limit reached after seven steps"),
            None
        );
        assert_eq!(parse_step_limit("step limit reached after +7 steps"), None);
        assert_eq!(
            parse_step_limit("step limit reached after 18446744073709551616 steps"),
            None,
            "an out-of-range count is not a valid reason"
        );
        assert_eq!(parse_step_limit(""), None);
    }

    #[test]
    fn step_limit_payload_matches_the_wire_shape() {
        let payload = SessionExecutionStepLimit {
            session_id: "ses_x".to_owned(),
            steps: 7,
        };
        let data = serde_json::to_value(&payload).unwrap();
        assert_eq!(data, serde_json::json!({"sessionID": "ses_x", "steps": 7}));
        assert!(
            !data.to_string().contains("null"),
            "the payload has no optional fields to leak as null"
        );
        let parsed: SessionExecutionStepLimit =
            serde_json::from_value(serde_json::json!({"sessionID": "ses_x", "steps": 7})).unwrap();
        assert_eq!(parsed, payload);
        assert_eq!(
            <SessionExecutionStepLimit as EventPayload>::TYPE,
            "session.execution.step_limit"
        );
        assert_eq!(<SessionExecutionStepLimit as EventPayload>::VERSION, 1);
        assert_eq!(
            <SessionExecutionStepLimit as EventPayload>::DURABLE,
            <SessionExecutionSucceeded as EventPayload>::DURABLE,
            "the qualifier is persisted wherever the terminal it qualifies is"
        );
    }

    #[test]
    fn non_finite_cost_on_step_and_usage_events_never_serializes_null() {
        let ended = SessionStepEnded {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            assistant_message_id: MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN"),
            finish: crate::message::FinishReason::Stop,
            raw_finish: None,
            native: None,
            cost: f64::NAN,
            tokens: crate::session::Tokens::default(),
            snapshot: None,
            files: None,
        };
        let ended_data = ended.data();
        assert_eq!(ended_data["cost"], 0.0);
        assert!(!ended_data.to_string().contains("null"));

        let failed = SessionStepFailed {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            assistant_message_id: MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN"),
            error: crate::message::StructuredError::new("ProviderError", "boom"),
            finish: None,
            raw_finish: None,
            native: None,
            cost: Some(f64::INFINITY),
            tokens: None,
            snapshot: None,
            files: None,
        };
        let failed_data = failed.data();
        assert!(failed_data.get("cost").is_none());
        assert!(!failed_data.to_string().contains("null"));

        let usage = SessionUsageUpdated {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            cost: f64::NEG_INFINITY,
            tokens: crate::session::Tokens::default(),
        };
        let usage_data = usage.data();
        assert_eq!(usage_data["cost"], 0.0);
        assert!(!usage_data.to_string().contains("null"));
    }
}

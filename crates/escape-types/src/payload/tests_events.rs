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

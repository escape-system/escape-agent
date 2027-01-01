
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

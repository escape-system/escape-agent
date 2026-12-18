use super::*;

#[test]
fn model_ref_reference_round_trips() {
    let model = ModelRef::new("anthropic", "claude-sonnet-4");
    assert_eq!(model.to_reference(), "anthropic/claude-sonnet-4");
    let with_variant = ModelRef {
        variant: Some("high".to_owned()),
        ..model
    };
    assert_eq!(
        with_variant.to_reference(),
        "anthropic/claude-sonnet-4#high"
    );
}

#[test]
fn session_status_discriminators_are_exact() {
    let idle = serde_json::to_value(SessionStatus::Idle).unwrap();
    assert_eq!(idle, serde_json::json!({"type": "idle"}));
    let busy = serde_json::to_value(SessionStatus::Busy).unwrap();
    assert_eq!(busy, serde_json::json!({"type": "busy"}));
    let retry = serde_json::to_value(SessionStatus::Retry {
        attempt: 2,
        message: "rate limited".to_owned(),
        action: None,
        next: 1_730_000_000_000,
    })
    .unwrap();
    assert_eq!(
        retry,
        serde_json::json!({
            "type": "retry",
            "attempt": 2,
            "message": "rate limited",
            "next": 1_730_000_000_000i64
        })
    );
    assert!(!retry.to_string().contains("null"));
}

#[test]
fn session_list_response_round_trips() {
    let fixture = serde_json::json!({
        "data": [{
            "id": "ses_0123456789abABCDEFGHIJKLMN",
            "projectID": "prj_0123456789abABCDEFGHIJKLMN",
            "cost": 0.0,
            "tokens": {
                "input": 10,
                "output": 5,
                "reasoning": 2,
                "cache": {"read": 3, "write": 1}
            },
            "time": {"created": 1_730_000_000_000i64, "updated": 1_730_000_001_000i64},
            "location": {"directory": "/work"}
        }],
        "cursor": {}
    });
    let parsed: SessionListResponse = serde_json::from_value(fixture.clone()).unwrap();
    assert_eq!(parsed.data[0].title, None);
    assert_eq!(
        serde_json::to_value(&parsed).unwrap(),
        fixture,
        "session list must round-trip"
    );
    let text = serde_json::to_string(&parsed).unwrap();
    assert!(
        !text.contains("null"),
        "optional fields must be omitted: {text}"
    );
}

fn session_with_outcome(outcome: &Value) -> Value {
    serde_json::json!({
        "id": "ses_0123456789abABCDEFGHIJKLMN",
        "projectID": "prj_0123456789abABCDEFGHIJKLMN",
        "cost": 0.0,
        "tokens": {
            "input": 1,
            "output": 1,
            "reasoning": 0,
            "cache": {"read": 0, "write": 0}
        },
        "outcome": outcome.clone(),
        "time": {"created": 1_730_000_000_000i64, "updated": 1_730_000_000_000i64},
        "location": {"directory": "/work"}
    })
}

#[test]
fn known_outcome_literals_round_trip() {
    for (literal, expected) in [
        ("succeeded", SessionOutcome::Succeeded),
        ("failed", SessionOutcome::Failed),
        ("interrupted", SessionOutcome::Interrupted),
    ] {
        let fixture = session_with_outcome(&Value::String(literal.to_owned()));
        let parsed: SessionInfo = serde_json::from_value(fixture.clone()).unwrap();
        assert_eq!(parsed.outcome, Some(expected), "{literal}");
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            fixture,
            "{literal} must round-trip unchanged"
        );
    }
}

#[test]
fn an_unknown_outcome_reads_as_absent_and_is_omitted() {
    // `step_limit` is the runtime's durable literal for a completed turn
    // whose step budget ended it. The wire enum has no such variant, so a
    // tolerant read maps it to `None` instead of failing the whole session.
    let fixture = session_with_outcome(&Value::String("step_limit".to_owned()));
    let parsed: SessionInfo = serde_json::from_value(fixture).expect("unknown outcome parses");
    assert_eq!(parsed.outcome, None);

    let reserialized = serde_json::to_value(&parsed).unwrap();
    assert!(
        reserialized.get("outcome").is_none(),
        "an unreadable outcome is omitted, never null: {reserialized}"
    );
    assert!(
        !reserialized.to_string().contains("null"),
        "optional fields must be omitted: {reserialized}"
    );

    // An unrelated unknown literal behaves the same way.
    let parsed: SessionInfo =
        serde_json::from_value(session_with_outcome(&Value::String("cancelled".to_owned())))
            .expect("unrelated unknown outcome parses");
    assert_eq!(parsed.outcome, None);
}

#[test]
fn an_explicitly_absent_outcome_stays_absent() {
    let fixture = serde_json::json!({
        "id": "ses_0123456789abABCDEFGHIJKLMN",
        "projectID": "prj_0123456789abABCDEFGHIJKLMN",
        "cost": 0.0,
        "tokens": {
            "input": 0,
            "output": 0,
            "reasoning": 0,
            "cache": {"read": 0, "write": 0}
        },
        "time": {"created": 1, "updated": 1},
        "location": {"directory": "/work"}
    });
    let parsed: SessionInfo = serde_json::from_value(fixture.clone()).unwrap();
    assert_eq!(parsed.outcome, None);
    assert_eq!(serde_json::to_value(&parsed).unwrap(), fixture);
}

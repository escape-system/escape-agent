use super::super::EventPayload;
use super::*;

#[test]
fn absent_compaction_optionals_are_omitted_not_null() {
    let started = SessionCompactionStarted {
        session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
        reason: "auto".to_owned(),
        input_id: None,
        inbox_id: None,
        trigger: None,
        estimate_tokens: None,
        trigger_tokens: None,
        ceiling_tokens: None,
    };
    let json = serde_json::to_string(&started).unwrap();
    assert!(
        !json.contains("inboxID"),
        "absent inbox id must be omitted, got {json}"
    );
    assert!(!json.contains("trigger"), "got {json}");
    assert!(!json.contains("Tokens"), "got {json}");
    assert!(!json.contains("null"), "got {json}");

    // The compatibility field is untouched by the additions.
    let parsed: SessionCompactionStarted = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, started);

    let ended = SessionCompactionEnded {
        session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
        reason: "guard".to_owned(),
        input_id: None,
        model: None,
        native: None,
        text: "summary".to_owned(),
        cost: None,
        tokens: None,
        inbox_id: None,
        trigger: None,
        before_tokens: None,
        after_tokens: None,
    };
    let json = serde_json::to_string(&ended).unwrap();
    assert!(!json.contains("inboxID"), "got {json}");
    assert!(!json.contains("inputID"), "got {json}");
    assert!(!json.contains("null"), "got {json}");
    assert_eq!(
        serde_json::from_str::<SessionCompactionEnded>(&json).unwrap(),
        ended
    );

    let failed = SessionCompactionFailed {
        session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
        reason: "auto".to_owned(),
        error: StructuredError::new("CompactionError", "boom"),
        input_id: None,
        cost: None,
        tokens: None,
        inbox_id: None,
        trigger: None,
    };
    let json = serde_json::to_string(&failed).unwrap();
    assert!(!json.contains("inboxID"), "got {json}");
    assert!(!json.contains("null"), "got {json}");
    assert_eq!(
        serde_json::from_str::<SessionCompactionFailed>(&json).unwrap(),
        failed
    );
}

#[test]
fn compaction_trigger_uses_the_exact_wire_strings() {
    for (trigger, wire) in [
        (CompactionTrigger::Guard, "guard"),
        (CompactionTrigger::Overflow, "overflow"),
        (CompactionTrigger::Manual, "manual"),
        (CompactionTrigger::Observer, "observer"),
        (CompactionTrigger::Command, "command"),
    ] {
        assert_eq!(serde_json::to_value(trigger).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<CompactionTrigger>(serde_json::json!(wire)).unwrap(),
            trigger
        );
        assert_eq!(CompactionTrigger::from_reason(wire), Some(trigger));
    }
    assert_eq!(CompactionTrigger::from_reason("auto"), None);
    assert_eq!(CompactionTrigger::from_reason(""), None);
}

#[test]
fn compaction_suggested_round_trips_with_optional_ceiling() {
    let payload = SessionCompactionSuggested {
        session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
        trigger: CompactionTrigger::Observer,
        estimate_tokens: 170_500,
        trigger_tokens: 170_000,
        ceiling_tokens: None,
    };
    let data = payload.data();
    assert_eq!(
        data,
        serde_json::json!({
            "sessionID": "ses_0123456789abABCDEFGHIJKLMN",
            "trigger": "observer",
            "estimateTokens": 170_500,
            "triggerTokens": 170_000
        })
    );
    assert_eq!(
        <SessionCompactionSuggested as EventPayload>::TYPE,
        "session.compaction.suggested"
    );
    let round_trip: SessionCompactionSuggested = serde_json::from_value(data).unwrap();
    assert_eq!(round_trip, payload);

    let with_ceiling = SessionCompactionSuggested {
        ceiling_tokens: Some(200_000),
        ..payload
    };
    assert_eq!(with_ceiling.data()["ceilingTokens"], 200_000);
}

#[test]
fn compaction_events_round_trip_with_every_trigger() {
    let started = SessionCompactionStarted {
        session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
        reason: "guard".to_owned(),
        input_id: Some(MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN")),
        inbox_id: Some(MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN")),
        trigger: Some(CompactionTrigger::Guard),
        estimate_tokens: Some(175_000),
        trigger_tokens: Some(170_000),
        ceiling_tokens: Some(200_000),
    };
    let data = started.data();
    assert_eq!(data["inboxID"], "msg_0123456789abABCDEFGHIJKLMN");
    assert_eq!(data["trigger"], "guard");
    assert_eq!(data["estimateTokens"], 175_000);
    assert_eq!(data["triggerTokens"], 170_000);
    assert_eq!(data["ceilingTokens"], 200_000);
    assert_eq!(
        serde_json::from_value::<SessionCompactionStarted>(data).unwrap(),
        started
    );
}

#[test]
fn compaction_level_parses_unified_slash_commands_and_grades() {
    for bare in ["/compact", "/compaction", "/compress", " /COMPRESS "] {
        let parsed = CompactionLevel::parse_slash_invocation(bare).expect("bare match");
        assert_eq!(parsed.level, CompactionLevel::Standard);
        assert!(!parsed.explicit_level);
        assert_eq!(parsed.note, None);
    }
    assert!(CompactionLevel::parse_slash_invocation("/compactor").is_none());

    let deep = CompactionLevel::parse_slash_invocation("/compaction 3 preserve schema")
        .expect("deep match");
    assert_eq!(deep.level, CompactionLevel::Deep);
    assert!(deep.explicit_level);
    assert_eq!(deep.note.as_deref(), Some("preserve schema"));

    let full = CompactionLevel::parse_slash_invocation("/compress full").expect("full match");
    assert_eq!(full.level, CompactionLevel::Full);
    assert_eq!(full.level.keep_tokens(15_000), 0);

    let light =
        CompactionLevel::parse_slash_invocation("/compact light keep recent").expect("light");
    assert_eq!(light.level, CompactionLevel::Light);
    assert_eq!(light.level.keep_tokens(15_000), 24_000);
    assert_eq!(light.note.as_deref(), Some("keep recent"));

    let note_only = CompactionLevel::parse_slash_invocation("/compaction focus on failing test")
        .expect("note only");
    assert_eq!(note_only.level, CompactionLevel::Standard);
    assert!(!note_only.explicit_level);
    assert_eq!(note_only.note.as_deref(), Some("focus on failing test"));

    // English words like `clean`, `reset`, `high` followed by a note must stay notes.
    for phrase in [
        "/compact clean up old tool errors",
        "/compact reset focus to auth bug",
        "/compact high priority items only",
    ] {
        let parsed = CompactionLevel::parse_slash_invocation(phrase).expect("phrase match");
        assert_eq!(parsed.level, CompactionLevel::Standard, "{phrase}");
        assert!(!parsed.explicit_level, "{phrase}");
        assert!(parsed.note.is_some(), "{phrase}");
    }
    // Standalone alias without trailing words still activates the grade.
    let solo_clean = CompactionLevel::parse_slash_invocation("/compact clean").expect("solo clean");
    assert_eq!(solo_clean.level, CompactionLevel::Full);
    assert!(solo_clean.explicit_level);
    assert_eq!(solo_clean.note, None);

    assert_eq!(
        CompactionLevel::Light.keep_tokens_for_window(15_000, 8_000),
        8_000
    );
}

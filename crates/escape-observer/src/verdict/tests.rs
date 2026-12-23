use super::*;
use serde_json::json;

fn cfg() -> ObserverConfig {
    ObserverConfig {
        nudge_max_chars: 40,
        ..ObserverConfig::default()
    }
}

#[test]
fn parses_valid_verdicts_and_fences() {
    let none =
        parse_verdict(r#"{"action":"none","reason":"on schedule"}"#, &cfg()).expect("none verdict");
    assert_eq!(none.action, ObserverAction::None);

    let nudge = parse_verdict(
        "```json\n{\"action\":\"nudge\",\"target\":\"ses_child\",\
         \"reason\":\"stalled with no activity\",\"message\":\"check the failing test\"}\n```",
        &cfg(),
    )
    .expect("fenced nudge");
    assert_eq!(nudge.action, ObserverAction::Nudge);
    assert_eq!(nudge.target.as_deref(), Some("ses_child"));
    assert_eq!(nudge.message.as_deref(), Some("check the failing test"));

    let repair = parse_verdict(
        r#"{"action":"repair","target":"tc_1","reason":"hung shell",
            "repair":{"kind":"cancel_tool","args":{}}}"#,
        &cfg(),
    )
    .expect("repair");
    assert_eq!(
        repair.repair.as_ref().and_then(|repair| repair.kind),
        Some(RepairKind::CancelTool)
    );

    let done = parse_verdict(
        r#"{"action":"goal_done","target":"gol_1","reason":"all criteria verified",
            "goal_evidence":["tc_1","msg_2"]}"#,
        &cfg(),
    )
    .expect("done");
    assert_eq!(done.goal_evidence.len(), 2);

    let with_preamble = parse_verdict(
        "Here is the supervisor evaluation:\n```json\n{\"action\":\"none\",\"reason\":\"on track\"}\n```\nHope this helps.",
        &cfg(),
    )
    .expect("fence with preamble");
    assert_eq!(with_preamble.action, ObserverAction::None);
}

#[test]
fn ladder_repair_kinds_parse_and_round_trip() {
    for (name, kind) in [
        ("notify", RepairKind::Notify),
        ("steer", RepairKind::Steer),
        ("requeue", RepairKind::Requeue),
        ("checkpoint", RepairKind::Checkpoint),
        ("retry_tool", RepairKind::RetryTool),
        ("cancel_tool", RepairKind::CancelTool),
        ("restart_subagent", RepairKind::RestartSubagent),
        ("compact_context", RepairKind::CompactContext),
    ] {
        assert_eq!(kind.as_str(), name);
        let wire = serde_json::to_value(kind).expect("kind serializes");
        assert_eq!(wire, json!(name), "serde wire name for {name}");
        let decoded: RepairKind = serde_json::from_value(wire).expect("kind deserializes");
        assert_eq!(decoded, kind);

        let verdict = parse_verdict(
            &json!({
                "action": "repair",
                "target": "tc_1",
                "reason": "escalate the repair ladder",
                "repair": {"kind": name, "args": {}}
            })
            .to_string(),
            &cfg(),
        )
        .expect("repair verdict parses");
        assert_eq!(
            verdict.repair.as_ref().and_then(|repair| repair.kind),
            Some(kind)
        );
    }
    assert!(RepairKind::Notify.is_ladder_non_destructive());
    assert!(RepairKind::Steer.is_ladder_non_destructive());
    assert!(RepairKind::Requeue.is_ladder_non_destructive());
    assert!(RepairKind::Checkpoint.is_ladder_non_destructive());
    assert!(RepairKind::RetryTool.is_ladder_non_destructive());
    assert!(!RepairKind::Notify.is_destructive());
    assert!(RepairKind::CancelTool.is_destructive());
    assert!(RepairKind::RestartSubagent.is_destructive());
    assert!(RepairKind::CompactContext.is_destructive());
    assert!(!RepairKind::Repost.is_destructive());
}

#[test]
fn rejects_invalid_verdicts() {
    assert!(matches!(
        parse_verdict(r#"{"action":"launch_missiles"}"#, &cfg()),
        Err(VerdictError::UnknownAction(_))
    ));
    assert!(matches!(
        parse_verdict(
            r#"{"action":"repair","target":"tc_1","reason":"x"}"#,
            &cfg()
        ),
        Err(VerdictError::RepairRequired)
    ));
    assert!(matches!(
        parse_verdict(
            r#"{"action":"goal_done","target":"gol_1","reason":"done","goal_evidence":[]}"#,
            &cfg()
        ),
        Err(VerdictError::MissingEvidence)
    ));
    assert!(matches!(
        parse_verdict(r#"{"action":"nudge","reason":"needs a nudge"}"#, &cfg()),
        Err(VerdictError::MissingField("target"))
    ));
    let long = parse_verdict(
        r#"{"action":"nudge","target":"ses_1","reason":"slow",
            "message":"012345678901234567890123456789012345678901"}"#,
        &cfg(),
    )
    .expect("an over-long nudge is truncated, not rejected");
    let text = long.message.expect("nudge message");
    assert_eq!(text.chars().count(), 40);
    assert!(text.ends_with('…'));
    assert!(text.starts_with("0123456789"));
    let long_reason = "word ".repeat(21);
    let truncated = parse_verdict(
        &json!({"action": "nudge", "target": "ses_1", "message": "go",
                "reason": long_reason})
        .to_string(),
        &cfg(),
    )
    .expect("over-long reason is truncated instead of triggering observer.unavailable");
    assert!(truncated.reason.split_whitespace().count() <= MAX_REASON_WORDS);
    assert!(truncated.reason.ends_with('…'));

    // Multiple / uppercase `<think>` blocks, prose `{braces}`, and `args: null`.
    let noisy = parse_verdict(
        "Intro with {not json} <THINK>step 1</THINK>\n<think>step 2</think>\n{\"action\":\"repair\",\"target\":\"tc_1\",\"reason\":\"hung call\",\"repair\":{\"kind\":\"notify\",\"args\":null}}",
        &cfg(),
    )
    .expect("noisy thinking + args: null parses cleanly");
    assert_eq!(noisy.action, ObserverAction::Repair);
    assert_eq!(noisy.repair.as_ref().unwrap().args, json!({}));
    assert!(matches!(
        parse_verdict(r#"{"action":"none","repair":{"kind":"repost"}}"#, &cfg()),
        Err(VerdictError::RepairNotAllowed)
    ));
    assert!(matches!(
        parse_verdict("not json", &cfg()),
        Err(VerdictError::InvalidJson(_))
    ));
}

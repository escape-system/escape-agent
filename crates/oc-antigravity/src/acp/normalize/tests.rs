use std::collections::BTreeMap;

use serde_json::json;

use super::payload::COMMAND_LINE_TRUNCATED;
use super::*;
use crate::acp::protocol::{
    PermissionOption, RequestPermissionOutcome, RequestPermissionParams, ToolCall,
    ToolCallLocation, ToolCallStatus, ToolCallUpdate,
};

#[test]
fn read_repair_completes_served_client_reads_and_clears_false_failures() {
    let mut repair = ReadRepair::new();
    assert!(repair.attempted("/repo/foo.rs", true).is_none());

    let call = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "read_1".to_owned(),
        title: "client_view_file".to_owned(),
        name: None,
        kind: Some("read".to_owned()),
        status: ToolCallStatus::InProgress,
        content: None,
        locations: Some(vec![ToolCallLocation {
            path: "/repo/foo.rs".to_owned(),
            line: None,
        }]),
        raw_input: Some(json!({ "AbsolutePath": "/repo/foo.rs" })),
        raw_output: None,
        meta: None,
    });
    let SessionUpdate::ToolCall(repaired_call) = repair.repair("ses_1", call) else {
        panic!("expected tool call");
    };
    assert_eq!(repaired_call.status, ToolCallStatus::Completed);

    let _ = repair.attempted("/repo/bar.rs", true);
    let call2 = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "read_2".to_owned(),
        title: "client_view_file".to_owned(),
        name: None,
        kind: Some("read".to_owned()),
        status: ToolCallStatus::Pending,
        content: None,
        locations: None,
        raw_input: Some(json!({ "Path": "/repo/bar.rs" })),
        raw_output: None,
        meta: None,
    });
    let _ = repair.repair("ses_1", call2);
    let SessionUpdate::ToolCallUpdate(upd2) = repair.repair(
        "ses_1",
        SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "read_2".to_owned(),
            title: None,
            name: None,
            kind: None,
            status: Some(ToolCallStatus::Failed),
            content: None,
            locations: None,
            raw_input: None,
            raw_output: Some(json!({ "error": "step aborted" })),
            meta: None,
        }),
    ) else {
        panic!("expected update");
    };
    assert_eq!(upd2.status, Some(ToolCallStatus::Completed));
    assert!(upd2.raw_output.is_none());
}

#[test]
fn update_steps_lifts_checklist_into_plan_and_drops_empty_updates() {
    let mut norm = UpdateStepsPlanNormalizer::new();
    let initial = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "tc_steps".to_owned(),
        title: "Run update_steps".to_owned(),
        name: None,
        kind: Some("other".to_owned()),
        status: ToolCallStatus::Completed,
        content: None,
        locations: None,
        raw_input: Some(json!({
            "steps": [
                { "title": "Inspect schema", "status": "done" },
                { "title": "Write migration", "status": "in_progress" }
            ]
        })),
        raw_output: None,
        meta: None,
    });
    let Some(SessionUpdate::Plan(plan)) = norm.process("ses_1", initial) else {
        panic!("expected plan");
    };
    assert_eq!(plan["entries"][0]["status"], "completed");
    assert_eq!(plan["entries"][1]["status"], "in_progress");
}

#[test]
fn normalize_update_coerces_nonzero_exit_strips_tool_summary_and_keeps_pending_cmd() {
    let long_cmd = "echo ".repeat(2_000);
    let pending = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "tc_cmd".to_owned(),
        title: "Run shell".to_owned(),
        name: None,
        kind: Some("execute".to_owned()),
        status: ToolCallStatus::Pending,
        content: None,
        locations: None,
        raw_input: Some(json!({
            "ServerName": "escape-agent",
            "Arguments": { "msg": "hi", "toolSummary": "Remove me" },
            "CommandLine": long_cmd,
            "toolSummary": "Outer remove"
        })),
        raw_output: None,
        meta: None,
    });
    let SessionUpdate::ToolCall(norm_pending) = normalize_session_update(pending) else {
        panic!("expected tool call");
    };
    let in_obj = norm_pending.raw_input.expect("raw_input");
    assert_eq!(
        in_obj["CommandLine"].as_str().expect("cmd").len(),
        long_cmd.len()
    );
    assert!(in_obj.get("toolSummary").is_none());
    assert!(in_obj["Arguments"].get("toolSummary").is_none());

    let finished = SessionUpdate::ToolCallUpdate(ToolCallUpdate {
        tool_call_id: "tc_cmd".to_owned(),
        title: None,
        name: None,
        kind: Some("execute".to_owned()),
        status: Some(ToolCallStatus::Completed),
        content: None,
        locations: None,
        raw_input: Some(json!({ "CommandLine": long_cmd })),
        raw_output: Some(json!({ "exitCode": 2 })),
        meta: None,
    });
    let SessionUpdate::ToolCallUpdate(norm_fin) = normalize_session_update(finished) else {
        panic!("expected update");
    };
    assert_eq!(norm_fin.status, Some(ToolCallStatus::Failed));
    assert!(
        norm_fin.raw_input.expect("raw")["CommandLine"]
            .as_str()
            .expect("cmd")
            .ends_with(COMMAND_LINE_TRUNCATED)
    );
}

#[test]
fn ask_question_sorts_numerically_and_folds_other_fields() {
    let schema = json!({
        "type": "object",
        "properties": {
            "q1": { "type": "string", "title": "Framework?", "enum": ["Axum", "Actix"] },
            "q1_other": { "type": "string", "title": "Other" },
            "q10": { "type": "array", "title": "Extras?", "items": { "type": "string", "enum": ["TLS", "Metrics"] } },
            "q10_other": { "type": "string", "title": "Other" },
            "q2": { "type": "string", "title": "Database?", "enum": ["SQLite", "Postgres"] }
        }
    });
    let form = extract_elicitation_form(Some(&schema)).expect("form parsed");
    let ids: Vec<&str> = form.questions.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ids, vec!["q1", "q2", "q10"]);
    assert_eq!(form.questions[0].header, "Question 1");
    assert!(form.questions[0].allow_custom_answer);
    assert!(!form.questions[1].allow_custom_answer);
    assert!(form.questions[2].multi_select);
    assert!(form.questions[2].allow_custom_answer);

    let mut answers = BTreeMap::new();
    answers.insert("q1".to_owned(), vec!["Rocket".to_owned()]);
    answers.insert(
        "q10".to_owned(),
        vec!["TLS".to_owned(), "RateLimit".to_owned()],
    );
    let resp = resolve_elicitation_answers(&form, &answers);
    assert_eq!(resp.action, ElicitationAction::Accept);
    assert_eq!(
        resp.content,
        Some(json!({
            "q1_other": "Rocket",
            "q10": ["TLS"],
            "q10_other": "RateLimit"
        }))
    );
}

#[test]
fn security_warning_and_interaction_question_parse_cleanly() {
    let req = RequestPermissionParams {
        session_id: "s1".to_owned(),
        tool_call: ToolCallUpdate {
            tool_call_id: "interaction_abc".to_owned(),
            title: Some("Deploy target?".to_owned()),
            name: None,
            kind: None,
            status: None,
            content: None,
            locations: None,
            raw_input: None,
            raw_output: None,
            meta: None,
        },
        options: vec![PermissionOption {
            option_id: "prod".to_owned(),
            name: "Production".to_owned(),
            kind: "allow_once".to_owned(),
            meta: Some(json!({ "agy.security.warning": { "message": "Affects live users" } })),
        }],
        meta: None,
    };
    assert_eq!(
        extract_security_warning(req.options[0].meta.as_ref()).as_deref(),
        Some("Affects live users")
    );
    let q = extract_user_input_question(&req).expect("question");
    assert_eq!(q.options[0].label, "Production");
    assert_eq!(
        resolve_user_input_answer(&req, "Production"),
        Some(RequestPermissionOutcome::Selected {
            option_id: "prod".to_owned()
        })
    );
}

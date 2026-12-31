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

#[test]
fn normalize_update_in_roots_confines_pre_edit_reads_and_interaction_filters_reject() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    let secret = dir.path().join("secret.txt");
    std::fs::create_dir_all(&workspace).expect("mkdir");
    std::fs::write(&secret, "top_secret_line\nSECRET_CONTEXT_LEAK\n").expect("write secret");
    let ws_file = workspace.join("app.rs");
    std::fs::write(&ws_file, "old_fn();\nkeep_line();\n").expect("write ws");

    let mk_diff_call = |path: &std::path::Path, target: &str| {
        SessionUpdate::ToolCall(ToolCall {
            tool_call_id: "tc_diff".to_owned(),
            title: "replace_file_content".to_owned(),
            name: None,
            kind: Some("edit".to_owned()),
            status: ToolCallStatus::Pending,
            content: Some(vec![json!({
                "type": "diff",
                "path": path.to_string_lossy(),
                "oldText": null,
                "newText": "new_fn();\n"
            })]),
            locations: None,
            raw_input: Some(json!({
                "TargetFile": path.to_string_lossy(),
                "TargetContent": target,
                "ReplacementContent": "new_fn();"
            })),
            raw_output: None,
            meta: None,
        })
    };

    // Out-of-workspace file must never be read or leak surrounding file context into patch.
    let denied = normalize_session_update_in_roots(
        mk_diff_call(&secret, "top_secret_line"),
        std::slice::from_ref(&workspace),
    );
    let SessionUpdate::ToolCall(tc_denied) = denied else {
        panic!("expected ToolCall");
    };
    let denied_patch = tc_denied
        .content
        .as_ref()
        .and_then(|c| c[0].get("patch"))
        .expect("patch fallback");
    assert_eq!(denied_patch["format"], "snippet");
    assert!(
        !denied_patch["text"]
            .as_str()
            .unwrap_or_default()
            .contains("SECRET_CONTEXT_LEAK"),
        "outside file context leaked: {denied_patch}"
    );

    // In-workspace file IS allowed and resolves placed context without `snippet` format marker.
    let allowed =
        normalize_session_update_in_roots(mk_diff_call(&ws_file, "old_fn();"), &[workspace]);
    let SessionUpdate::ToolCall(tc_allowed) = allowed else {
        panic!("expected ToolCall");
    };
    let allowed_patch = tc_allowed
        .content
        .as_ref()
        .and_then(|c| c[0].get("patch"))
        .expect("placed patch");
    assert!(
        allowed_patch.get("format").is_none(),
        "expected placed diff: {allowed_patch}"
    );
    let diff_text = allowed_patch["text"].as_str().unwrap_or_default();
    assert!(
        diff_text.contains("@@ -1,1 +1,1 @@")
            && diff_text.contains("-old_fn();")
            && diff_text.contains("+new_fn();"),
        "in-root diff: {diff_text}"
    );
}

#[test]
fn interaction_filters_all_reject_questions_and_validates_strict_enum() {
    // Interaction: all-reject_always options must hide the question, and hidden options must not match.
    let all_reject = RequestPermissionParams {
        session_id: "s1".to_owned(),
        tool_call: ToolCallUpdate {
            tool_call_id: "interaction_only_reject".to_owned(),
            title: Some("Question".to_owned()),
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
            option_id: "deny_forever".to_owned(),
            name: "Never".to_owned(),
            kind: "reject_always".to_owned(),
            meta: None,
        }],
        meta: None,
    };
    assert!(extract_user_input_question(&all_reject).is_none());
    assert!(resolve_user_input_answer(&all_reject, "Never").is_none());

    // Elicitation single-select without `_other` must reject out-of-enum answers instead of accepting them.
    let schema = json!({
        "type": "object",
        "properties": {
            "env": { "type": "string", "title": "Env", "enum": ["dev", "prod"] }
        }
    });
    let form = extract_elicitation_form(Some(&schema)).expect("form");
    let mut bad_ans = BTreeMap::new();
    bad_ans.insert("env".to_owned(), vec!["staging".to_owned()]);
    let resp = resolve_elicitation_answers(&form, &bad_ans);
    assert_eq!(resp.action, ElicitationAction::Cancel);
}

#[test]
fn reset_session_clears_plan_and_read_repair_state() {
    let mut repair = ReadRepair::new();
    let _ = repair.attempted_for_session("ses_a", "/tmp/a.rs", true);
    repair.reset_session("ses_a");
    let call_a = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "tc_a".to_owned(),
        title: "client_view_file".to_owned(),
        name: None,
        kind: Some("read".to_owned()),
        status: ToolCallStatus::Pending,
        content: None,
        locations: Some(vec![ToolCallLocation {
            path: "/tmp/a.rs".to_owned(),
            line: None,
        }]),
        raw_input: None,
        raw_output: None,
        meta: None,
    });
    let SessionUpdate::ToolCall(after_reset) = repair.repair("ses_a", call_a) else {
        panic!("expected tool call");
    };
    assert_eq!(after_reset.status, ToolCallStatus::Pending);

    let mut norm = UpdateStepsPlanNormalizer::new();
    let pending_steps = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "tc_steps_pending".to_owned(),
        title: "Run update_steps".to_owned(),
        name: None,
        kind: Some("other".to_owned()),
        status: ToolCallStatus::Pending,
        content: None,
        locations: None,
        raw_input: Some(json!({ "steps": [] })),
        raw_output: None,
        meta: None,
    });
    assert!(norm.process("ses_a", pending_steps).is_some());
    assert!(norm.tracked_calls.contains("ses_a\0tc_steps_pending"));
    norm.reset_session("ses_a");
    assert!(!norm.tracked_calls.contains("ses_a\0tc_steps_pending"));
}

#[test]
fn normalizes_oversized_tool_content_media_blobs_and_inline_data_uris() {
    let huge_b64 = "A".repeat(10_000);
    let inline_uri = format!("before data:image/png;base64,{huge_b64} after");
    let huge_text = "x".repeat(TOOL_TEXT_LIMIT + 500);
    let call = SessionUpdate::ToolCall(ToolCall {
        tool_call_id: "tc_media".to_owned(),
        title: "view_file".to_owned(),
        name: None,
        kind: Some("read".to_owned()),
        status: ToolCallStatus::Completed,
        content: Some(vec![
            json!({
                "type": "content",
                "content": {
                    "type": "image",
                    "mimeType": "image/png",
                    "data": huge_b64,
                }
            }),
            json!({
                "type": "content",
                "content": {
                    "type": "resource",
                    "resource": {
                        "uri": "file:///doc.pdf",
                        "mimeType": "application/pdf",
                        "blob": huge_b64,
                    }
                }
            }),
            json!({
                "type": "content",
                "content": {
                    "type": "text",
                    "text": inline_uri,
                }
            }),
            json!({
                "type": "diff",
                "path": "src/lib.rs",
                "patch": {"text": "@@ -1 +1 @@"},
                "oldText": huge_text,
                "newText": huge_text,
            }),
        ]),
        locations: None,
        raw_input: None,
        raw_output: Some(json!({ "preview": inline_uri })),
        meta: None,
    });
    let SessionUpdate::ToolCall(norm) = normalize_session_update(call) else {
        panic!("expected tool call");
    };
    let content = norm.content.expect("content");
    assert_eq!(content[0]["content"]["type"], "text");
    assert!(
        content[0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("omitted")
    );
    assert!(content[1]["content"]["resource"].get("blob").is_none());
    assert!(
        content[1]["content"]["resource"]["text"]
            .as_str()
            .unwrap()
            .contains("binary resource")
    );
    let sanitized_text = content[2]["content"]["text"].as_str().unwrap();
    assert!(sanitized_text.contains("[inline image/png data omitted:"));
    assert!(sanitized_text.contains("after"));
    assert!(
        content[3]["oldText"]
            .as_str()
            .unwrap()
            .contains("see patch")
    );
    assert!(
        norm.raw_output.unwrap()["preview"]
            .as_str()
            .unwrap()
            .contains("[inline image/png data omitted:")
    );
}

#[test]
fn sanitizes_oversized_media_chunks_in_message_and_thought_updates() {
    use super::super::protocol::{ContentBlock, ContentChunk};

    let huge_b64 = "B".repeat(5_000);
    let img_chunk = SessionUpdate::AgentMessageChunk(ContentChunk {
        message_id: Some("m1".to_owned()),
        content: ContentBlock::Image {
            mime_type: "image/png".to_owned(),
            data: huge_b64.clone(),
            uri: Some("file:///shot.png".to_owned()),
        },
    });
    let SessionUpdate::AgentMessageChunk(norm_img) = normalize_session_update(img_chunk) else {
        panic!("expected agent message chunk");
    };
    match norm_img.content {
        ContentBlock::Text { text, .. } => {
            assert!(
                text.contains("[image image/png (file:///shot.png):"),
                "{text}"
            );
            assert!(text.contains("omitted"), "{text}");
        }
        other => panic!("expected text placeholder, got {other:?}"),
    }

    let thought_chunk = SessionUpdate::AgentThoughtChunk(ContentChunk {
        message_id: None,
        content: ContentBlock::Text {
            text: format!("pre data:image/jpeg;base64,{huge_b64} post"),
            annotations: None,
        },
    });
    let SessionUpdate::AgentThoughtChunk(norm_thought) = normalize_session_update(thought_chunk)
    else {
        panic!("expected thought chunk");
    };
    match norm_thought.content {
        ContentBlock::Text { text, .. } => {
            assert!(text.contains("[inline image/jpeg data omitted:"), "{text}");
            assert!(text.contains("post"), "{text}");
        }
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn read_repair_isolates_identical_tool_call_ids_across_sessions() {
    let mut repair = ReadRepair::new();
    let mk_read = |path: &str| {
        SessionUpdate::ToolCall(ToolCall {
            tool_call_id: "read_shared".to_owned(),
            title: "client_view_file".to_owned(),
            name: None,
            kind: Some("read".to_owned()),
            status: ToolCallStatus::Pending,
            content: None,
            locations: None,
            raw_input: Some(json!({ "AbsolutePath": path })),
            raw_output: None,
            meta: None,
        })
    };
    let _ = repair.repair("ses_a", mk_read("/repo/a.rs"));
    let _ = repair.repair("ses_b", mk_read("/repo/b.rs"));

    assert_eq!(
        repair.attempted_for_session("ses_b", "/repo/b.rs", true),
        Some(("ses_b".to_owned(), "read_shared".to_owned()))
    );

    // Completing ses_b must not clear or alter ses_a's open read with the same tool_call_id.
    let SessionUpdate::ToolCallUpdate(upd_b) = repair.repair(
        "ses_b",
        SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "read_shared".to_owned(),
            title: None,
            name: None,
            kind: None,
            status: Some(ToolCallStatus::Failed),
            content: None,
            locations: None,
            raw_input: None,
            raw_output: Some(json!({ "error": "err" })),
            meta: None,
        }),
    ) else {
        panic!("expected update");
    };
    assert_eq!(upd_b.status, Some(ToolCallStatus::Completed));

    // ses_a was NOT served, so its failure stays Failed.
    let SessionUpdate::ToolCallUpdate(upd_a) = repair.repair(
        "ses_a",
        SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "read_shared".to_owned(),
            title: None,
            name: None,
            kind: None,
            status: Some(ToolCallStatus::Failed),
            content: None,
            locations: None,
            raw_input: None,
            raw_output: Some(json!({ "error": "real error" })),
            meta: None,
        }),
    ) else {
        panic!("expected update");
    };
    assert_eq!(upd_a.status, Some(ToolCallStatus::Failed));
    assert!(upd_a.raw_output.is_some());
}

//! Project-scoped context boxes, skills, and instruction deltas.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use oc_store::{BoxQuery, NewSession, WriteBox};
use serde_json::json;

use crate::support::*;

fn write_skill(
    work: &Path,
    id: &str,
    name: &str,
    description: Option<&str>,
    autoinvoke: Option<bool>,
) {
    let directory = work.join(".opencode").join("skill").join(id);
    std::fs::create_dir_all(&directory).expect("skill dir");
    let mut content = format!("---\nname: {name}\n");
    if let Some(description) = description {
        let _ = writeln!(content, "description: {description}");
    }
    if let Some(autoinvoke) = autoinvoke {
        let _ = write!(content, "metadata:\n  opencode/autoinvoke: {autoinvoke}\n");
    }
    content.push_str("---\nSkill body.\n");
    std::fs::write(directory.join("SKILL.md"), content).expect("skill file");
}

fn request_tool_result(request: &oc_llm::LlmRequest, index: usize) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            oc_llm::ContentPart::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .nth(index)
        .unwrap_or_default()
        .to_owned()
}

fn request_contains(request: &oc_llm::LlmRequest, needle: &str) -> bool {
    request.system.iter().any(|part| part.contains(needle))
        || request.messages.iter().any(|message| {
            message.content.iter().any(|part| match part {
                oc_llm::ContentPart::Text { text } => text.contains(needle),
                oc_llm::ContentPart::ToolResult { content, .. } => content.contains(needle),
                oc_llm::ContentPart::ToolCall { .. }
                | oc_llm::ContentPart::Image { .. }
                | oc_llm::ContentPart::Document { .. } => false,
            })
        })
}

async fn seed_project_box(
    harness: &Harness,
    project_id: &str,
    key: &str,
    description: &str,
    content: &str,
) {
    harness
        .store
        .write_box_scoped(
            WriteBox {
                project_id: Some(project_id.to_owned()),
                scope: Some("project".to_owned()),
                key: key.to_owned(),
                description: Some(description.to_owned()),
                content: content.to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("project box");
}

#[tokio::test]
async fn project_box_index_appears_only_on_root_at_epoch_start_without_body_or_subagent_leak() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_sub",
                json!({
                    "description": "child check",
                    "prompt": "read project box architecture and report",
                    "background": false,
                    "expectation": expectation()
                }),
            ),
            text_script("child finished without auto project box injection"),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    // Seed another project and ensure its boxes stay isolated.
    harness
        .store
        .create_session(NewSession {
            id: "ses_other_project".to_owned(),
            parent_id: None,
            project_id: "prj_other_isolated".to_owned(),
            directory: "/tmp/other-prj".to_owned(),
            title: Some("other".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: oc_types::now_millis(),
        })
        .await
        .expect("other session");
    seed_project_box(
        &harness,
        "prj_other_isolated",
        "foreign-secret",
        "Other project note",
        "FOREIGN_PROJECT_BODY",
    )
    .await;
    seed_project_box(
        &harness,
        "prj_runtime_test",
        "architecture",
        "Workspace crate ownership and SQLite WAL rules",
        "SECRET_PROJECT_BODY_ONLY_ON_DEMAND",
    )
    .await;

    harness.prompt("delegate check").await;

    let requests = harness.model.requests();
    assert!(
        requests.len() >= 3,
        "expected root + child + root follow-up"
    );

    // Root turn receives the project box index & description only, never the body.
    let root_sys = &requests[0].system;
    assert!(
        root_sys[1].contains("<boxes scope=\"project\" project=\"prj_runtime_test\">"),
        "{}",
        root_sys[1]
    );
    assert!(
        root_sys[1].contains(
            "- [project] architecture (34 chars) — Workspace crate ownership and SQLite WAL rules"
        ),
        "{}",
        root_sys[1]
    );
    assert!(
        !root_sys[1].contains("SECRET_PROJECT_BODY_ONLY_ON_DEMAND"),
        "project box body must never be inlined: {}",
        root_sys[1]
    );
    assert!(
        !root_sys[1].contains("foreign-secret"),
        "other project box leaked: {}",
        root_sys[1]
    );

    // Child subagent (depth=1) does NOT get `<boxes scope="project">` auto-injected.
    let child_sys = requests[1].system.join("\n");
    assert!(
        !child_sys.contains("<boxes scope=\"project\""),
        "subagent should not receive project boxes automatically: {child_sys}"
    );
    assert!(!child_sys.contains("Workspace crate ownership"));
}

#[tokio::test]
async fn mid_turn_project_box_delete_immediately_drops_from_next_step_without_tail_spam() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "box_delete",
                "call_del",
                json!({
                    "key": "stale-claim",
                    "scope": "project",
                    "expectation": expectation()
                }),
            ),
            text_script("deleted stale project box"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness
        .store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_runtime_test".to_owned()),
                scope: Some("project".to_owned()),
                key: "stale-claim".to_owned(),
                description: Some("Old unverified heuristic".to_owned()),
                content: "Apply old_align.max(16) unconditionally.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("seed project box");

    harness.prompt("verify and delete stale box").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].system[1].contains("stale-claim"),
        "step 0 starts with project box index"
    );
    assert!(
        !requests[1].system.join("\n").contains("stale-claim"),
        "step 1 must immediately drop deleted project box from system prefix: {:?}",
        requests[1].system
    );
    // Notice step 1 contains the tool result from call_del (which says Box `stale-claim` deleted),
    // so check specifically that NO `<system-reminder>` or user injection repeats stale-claim.
    let has_stale_user_injection = requests[1].messages.iter().any(|msg| {
        msg.role == oc_llm::Role::User
            && msg.content.iter().any(|part| match part {
                oc_llm::ContentPart::Text { text } => {
                    text.contains("<system-reminder>") && text.contains("stale-claim")
                }
                _ => false,
            })
    });
    assert!(
        !has_stale_user_injection,
        "deleted project box must never emit or repeat <system-reminder>"
    );
}

#[tokio::test]
async fn mid_turn_tree_box_write_and_delete_stay_fresh_across_steps() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "box_write",
                "call_w",
                json!({
                    "key": "scratch",
                    "content": "temporary step note",
                    "description": "Step scratchpad",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "box_delete",
                "call_d",
                json!({
                    "key": "scratch",
                    "expectation": expectation()
                }),
            ),
            text_script("done cleanly"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness
        .prompt("write then delete box inside one turn")
        .await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 3);
    // Step 1 sees the newly written `scratch` box in the tail supplement.
    assert!(
        request_contains(&requests[1], "- [stable] scratch"),
        "step 1 should see mid-turn tree box write in epoch supplement"
    );
    // After step 1 deletes `scratch`, step 2 has NO `<system-reminder>` for `scratch`.
    let step2_has_reminder = requests[2].messages.iter().any(|msg| {
        msg.role == oc_llm::Role::User
            && msg.content.iter().any(|part| match part {
                oc_llm::ContentPart::Text { text } => {
                    text.contains("<system-reminder>") && text.contains("scratch")
                }
                _ => false,
            })
    });
    assert!(
        !step2_has_reminder,
        "step 2 must not re-inject deleted tree box in tail supplement"
    );
}

#[tokio::test]
async fn no_memory_tools_or_auto_scribe_in_runtime() {
    let scribe = FakeScribe::new("[]");
    let prompts = Arc::clone(&scribe);
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({"memory": {"auto_scribe": true}}),
        None,
    )
    .await
    .attach_scribe(scribe);

    harness.prompt("hello").await;

    let request = &harness.model.requests()[0];
    assert!(
        !request
            .tools
            .iter()
            .any(|tool| tool.name.starts_with("memory_")),
        "legacy memory_* tools must not be registered"
    );
    assert!(
        request.tools.iter().any(|tool| tool.name == "box_write"),
        "unified box_* tools must be registered"
    );
    assert!(
        prompts.prompts.lock().expect("prompts").is_empty(),
        "turn-end auto_scribe must never run"
    );
}

#[tokio::test]
async fn box_write_search_and_read_work_on_project_scope_through_registry() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "box_write",
                "call_write",
                json!({
                    "key": "build-lane",
                    "scope": "project",
                    "description": "Build lane configuration and port notes",
                    "content": "The build lane is quiet-river on port 9091.",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "box_search",
                "call_search",
                json!({
                    "query": "quiet-river",
                    "scope": "project",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "box_read",
                "call_read",
                json!({
                    "key": "build-lane",
                    "scope": "project",
                    "expectation": expectation()
                }),
            ),
            text_script("stored searched and read"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("save build lane note").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 4);
    assert!(request_tool_result(&requests[2], 1).contains("[project] build-lane"));
    assert!(
        request_tool_result(&requests[3], 2)
            .contains("The build lane is quiet-river on port 9091.")
    );
    // Mid-epoch creation should not emit tail `<system-reminder>` spam for project boxes.
    assert!(
        !request_contains(&requests[1], "<boxes scope=\"project\">"),
        "project box writes do not emit tail <system-reminder>"
    );

    let page = harness
        .store
        .list_boxes(BoxQuery {
            project_id: Some("prj_runtime_test".to_owned()),
            scope: Some("project".to_owned()),
            ..BoxQuery::default()
        })
        .await
        .expect("list project boxes");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0]["key"], "build-lane");
}

#[tokio::test]
async fn skill_index_filters_and_escapes() {
    let harness = Harness::new_with_setup(
        vec![text_script("ok")],
        Arc::new(AllowAll),
        json!({"permission": {"skill": {"gamma": "deny"}}}),
        None,
        |work| {
            write_skill(
                work,
                "alpha",
                "Rust & <Build>",
                Some("Use & verify <carefully>"),
                None,
            );
            write_skill(
                work,
                "beta",
                "Beta Skill",
                Some("Manually invoked only"),
                Some(false),
            );
            write_skill(work, "gamma", "Gamma Skill", Some("Denied by config"), None);
            write_skill(work, "delta", "Delta Skill", None, None);
        },
    )
    .await;

    harness.prompt("hi").await;

    let system = &harness.model.requests()[0].system[1];
    assert!(system.contains("<available_skills>"), "got {system:?}");
    assert!(system.contains("id=\"alpha\""));
    assert!(system.contains("Rust &amp; &lt;Build&gt;"));
    assert!(system.contains("Use &amp; verify &lt;carefully&gt;"));
    assert!(!system.contains("id=\"beta\""));
    assert!(!system.contains("id=\"gamma\""));
    assert!(!system.contains("id=\"delta\""));
    assert!(!system.contains("Rust & <Build>"));
}

#[tokio::test]
async fn agents_file_change_publishes_a_delta_before_the_next_call() {
    let harness = Harness::new_with_setup(
        vec![text_script("first"), text_script("second")],
        Arc::new(AllowAll),
        json!({}),
        None,
        |work| {
            std::fs::write(work.join("AGENTS.md"), "First instruction marker.\n")
                .expect("agents file");
        },
    )
    .await;

    harness.prompt("first").await;
    assert!(harness.model.requests()[0].system[1].contains("First instruction marker."));
    assert_eq!(harness.sink.count("session.instructions.updated"), 0);

    std::fs::write(
        harness.work.join("AGENTS.md"),
        "Second instruction marker.\n",
    )
    .expect("agents update");
    harness.prompt("second").await;

    let kinds = harness.sink.kinds();
    let updated = kinds
        .iter()
        .position(|kind| kind == "session.instructions.updated")
        .expect("instructions delta");
    let last_step = kinds
        .iter()
        .rposition(|kind| kind == "session.step.started")
        .expect("step started");
    assert!(updated < last_step, "delta must precede the next request");

    let data = harness
        .sink
        .data("session.instructions.updated")
        .pop()
        .expect("delta data");
    let delta = data["delta"].as_object().expect("delta map");
    assert!(
        delta.keys().any(|key| key.starts_with("discovery:")),
        "changed source is reported: {delta:?}"
    );
    for (key, value) in delta {
        let value = value.as_str().expect("delta values are strings");
        assert!(
            value == "removed"
                || (value.len() == 16 && value.chars().all(|c| c.is_ascii_hexdigit())),
            "delta[{key}] is a hash or \"removed\", got {value:?}"
        );
    }
    assert!(
        data["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Second instruction marker.")
    );
    let envelope = harness
        .sink
        .events
        .lock()
        .expect("events")
        .iter()
        .find(|event| event.kind == "session.instructions.updated")
        .cloned()
        .expect("instruction envelope");
    let durable = envelope.durable.expect("instruction deltas are durable");
    assert!(durable.seq > 0, "durable events carry a sequence number");
    assert_eq!(durable.version, 2);
    let logged = harness
        .store
        .events_after(&harness.session, 0, 1_000)
        .await
        .expect("event log");
    let stored = logged
        .iter()
        .find(|event| event.kind == "session.instructions.updated")
        .expect("instructions delta persisted before publish");
    assert_eq!(stored.version, 2);
    assert_eq!(stored.seq, durable.seq);

    let requests = harness.model.requests();
    let second = &requests[1].system[1];
    assert!(second.contains("Second instruction marker."));
    assert!(!second.contains("First instruction marker."));
}

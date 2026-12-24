//! Durable verification ledger, repo/snapshot scoping, subtree evidence,
//! nudge cap and restart persistence scenarios (`docs/34` §4.3).

use std::sync::Arc;

use escape_store::{Delivery, NewInbox};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::support::*;

async fn prompt_session(harness: &Harness, session: &str, text: &str) {
    let id = MessageId::new().into_inner();
    harness
        .store
        .enqueue(NewInbox {
            id,
            session_id: session.to_owned(),
            kind: "user".to_owned(),
            payload: json!({"text": text, "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue session prompt");
    harness.runtime.notify(session).await.expect("notify");
    harness
        .runtime
        .wait_idle(session, IDLE_WAIT)
        .await
        .expect("idle");
}

fn work_root(harness: &Harness) -> String {
    harness.work.to_string_lossy().into_owned()
}

fn last_event(harness: &Harness, kind: &str) -> Value {
    harness
        .sink
        .data(kind)
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("missing event {kind}"))
}

#[tokio::test]
async fn mutation_and_verification_ledger_survives_restart() {
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_ledger",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() { println!(\"hi\"); }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "shell",
                "call_verify_ledger",
                json!({
                    "command": "cargo test --help",
                    "expectation": expectation(),
                }),
            ),
            text_script("Verified and done."),
            named_tool_script(
                "write",
                "call_write_same",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() { println!(\"hi\"); }\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Code unchanged and already verified."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;

    harness.prompt("implement main").await;
    assert_eq!(harness.model.calls(), 3);
    let root = work_root(&harness);
    let mutations = harness
        .store
        .list_mutations(&root, 10)
        .await
        .expect("mutations");
    assert_eq!(mutations.len(), 1);
    assert_eq!(mutations[0].files, vec!["src/main.rs".to_owned()]);
    let verification = harness
        .store
        .list_verifications(Some(&root), None, None, 10)
        .await
        .expect("verifications");
    assert_eq!(verification.len(), 1);
    assert_eq!(verification[0].status, "passed");
    assert_eq!(verification[0].scope, "root");
    assert_eq!(verification[0].snapshot_hash, mutations[0].snapshot_hash);

    // Restart the runtime process against the same store; editing the same
    // content keeps the snapshot hash, so the durable passing verification
    // still covers it and no fresh nudge is emitted.
    harness.runtime = harness.restart();
    harness.prompt("re-save same file").await;
    assert_eq!(harness.model.calls(), 5);
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    assert_eq!(harness.sink.count("session.execution.succeeded"), 2);
    let verifications_after = harness
        .store
        .list_verifications(Some(&root), None, None, 10)
        .await
        .expect("verifications after restart");
    assert_eq!(verifications_after.len(), 1);
}

#[tokio::test]
async fn unchanged_code_is_not_nudged_after_passing_verification() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_unchanged",
                json!({
                    "path": "src/lib.rs",
                    "content": "pub fn answer() -> i32 { 42 }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "shell",
                "call_verify_unchanged",
                json!({
                    "command": "cargo check --help",
                    "expectation": expectation(),
                }),
            ),
            text_script("First turn complete."),
            text_script("Second turn without edits."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;

    harness.prompt("write and verify").await;
    harness.prompt("just summarize").await;
    assert_eq!(harness.model.calls(), 4);
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    assert_eq!(harness.sink.count("session.execution.succeeded"), 2);
}

#[tokio::test]
async fn repository_scoping_isolates_repo_a_and_repo_b() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_a",
                json!({
                    "path": "repo_a/src/a.rs",
                    "content": "pub fn a() -> i32 { 1 }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "write",
                "call_write_b",
                json!({
                    "path": "repo_b/src/b.rs",
                    "content": "pub fn b() -> i32 { 2 }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "shell",
                "call_verify_a",
                json!({
                    "command": "cargo test --help",
                    "workdir": "repo_a",
                    "expectation": expectation(),
                }),
            ),
            text_script("Repo A verified, stopping."),
            text_script("Still stopping without repo B verification."),
            text_script("Cap reached; cannot verify repo B."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            for repo in ["repo_a", "repo_b"] {
                let root = work.join(repo);
                std::fs::create_dir_all(root.join("src")).unwrap();
                std::fs::write(
                    root.join("Cargo.toml"),
                    format!("[package]\nname = \"{repo}\"\n"),
                )
                .unwrap();
            }
        },
    )
    .await;

    harness.prompt("edit both repos").await;
    assert_eq!(harness.model.calls(), 6);

    let repo_a = harness.work.join("repo_a").to_string_lossy().into_owned();
    let repo_b = harness.work.join("repo_b").to_string_lossy().into_owned();
    let verification = harness
        .store
        .list_verifications(Some(&repo_a), None, None, 10)
        .await
        .expect("repo A verifications");
    assert_eq!(
        verification.len(),
        1,
        "repo A verification must be filed under repo A"
    );
    let repo_b_verifications = harness
        .store
        .list_verifications(Some(&repo_b), None, None, 10)
        .await
        .expect("repo B verifications");
    assert!(repo_b_verifications.is_empty());

    let nudges = harness.sink.data("verification.nudge");
    assert_eq!(nudges.len(), 2, "repo B should be nudged and capped at 2");
    for nudge in &nudges {
        assert_eq!(nudge["repoRoot"].as_str(), Some(repo_b.as_str()));
        assert_eq!(nudge["blockerKey"].as_str(), Some("unverified:src/b.rs"));
    }
    let requests = harness.model.requests();
    assert!(
        request_contains(&requests[4], &repo_b),
        "nudge prompt must name the resolved repo root"
    );
    assert!(
        request_contains(&requests[4], "Repository root"),
        "nudge prompt must include repo root context"
    );
}

#[tokio::test]
async fn nudge_cap_persists_across_restart() {
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_cap",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Stopping once."),
            text_script("Stopping twice."),
            text_script("Stopping after cap."),
            named_tool_script(
                "write",
                "call_write_cap_again",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Still unverified after restart."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;

    harness.prompt("write without testing").await;
    assert_eq!(harness.model.calls(), 4);
    assert_eq!(harness.sink.count("verification.nudge"), 2);
    let mutation = last_event(&harness, "mutation.recorded");
    let repo_root = mutation["repoRoot"].as_str().expect("repoRoot").to_owned();
    let snapshot_hash = mutation["snapshotHash"]
        .as_str()
        .expect("snapshotHash")
        .to_owned();
    let count = harness
        .store
        .nudge_count(
            &harness.session,
            &repo_root,
            &snapshot_hash,
            "unverified:src/main.rs",
        )
        .await
        .expect("nudge count");
    assert_eq!(count, 2);

    harness.runtime = harness.restart();
    harness.prompt("still no tests").await;
    assert_eq!(harness.model.calls(), 6, "cap must suppress further nudges");
    assert_eq!(harness.sink.count("verification.nudge"), 2);
}

#[tokio::test]
async fn subtree_evidence_from_child_satisfies_root_without_root_shell() {
    let harness = Harness::new_with_setup(
        vec![
            // Child worker writes and verifies in the shared repository.
            named_tool_script(
                "write",
                "call_child_write",
                json!({
                    "path": "src/child.rs",
                    "content": "pub fn child() -> i32 { 7 }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "shell",
                "call_child_verify",
                json!({
                    "command": "cargo test --help",
                    "expectation": expectation(),
                }),
            ),
            text_script("Child verified its change."),
            // Root only summarizes; no root shell verification is run.
            text_script("Root confirms child evidence."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;

    let child = create_child(&harness, &harness.session, "ses_child_subtree", "engineer").await;
    prompt_session(&harness, &child, "child implement and verify").await;
    let root = work_root(&harness);
    let verifications = harness
        .store
        .list_verifications(Some(&root), None, None, 10)
        .await
        .expect("verifications");
    assert_eq!(verifications.len(), 1);
    assert_eq!(verifications[0].session_id, child);
    assert_eq!(verifications[0].scope, "subtree");
    assert_eq!(verifications[0].status, "passed");

    harness.prompt("root summarize").await;
    assert!(
        harness.sink.count("verification.nudge") == 0,
        "root must accept subtree evidence without root shell: events={:?}",
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 4);
    assert_eq!(harness.sink.count("session.execution.succeeded"), 2);
}

#[tokio::test]
async fn docs_only_child_and_unrelated_tree_are_not_nudged_for_other_sessions_code() {
    let harness = Harness::new_with_setup(
        vec![
            // Sibling A edits a code file and stops without verifying (nudged up to cap = 2).
            named_tool_script(
                "write",
                "call_code_write",
                json!({
                    "path": "src/other.rs",
                    "content": "pub fn other() -> i32 { 1 }\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("code worker stopping 1"),
            text_script("code worker stopping 2"),
            text_script("code worker stopping 3"),
            // Sibling B only writes documentation in the same repo.
            named_tool_script(
                "write",
                "call_docs_write",
                json!({
                    "path": "TEST_RESULTS.md",
                    "content": "# Gate E2\nAll docs.\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("docs worker done"),
            // Unrelated root session in the same repo only writes a summary.
            text_script("unrelated root done"),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;

    let code_child = create_child(&harness, &harness.session, "ses_code_sibling", "engineer").await;
    prompt_session(&harness, &code_child, "edit code without testing").await;
    assert_eq!(
        harness.sink.count("verification.nudge"),
        2,
        "code-editing child is nudged for its own edit"
    );

    let docs_child = create_child(&harness, &harness.session, "ses_docs_sibling", "general").await;
    prompt_session(&harness, &docs_child, "write gate e2 markdown only").await;
    assert_eq!(
        harness.sink.count("verification.nudge"),
        2,
        "docs-only child must not be nudged for another worker's code edits"
    );

    // Unrelated root session in the same repo must not inherit `harness.session` tree mutations.
    let other_root = "ses_unrelated_root";
    harness
        .store
        .create_session(escape_store::NewSession {
            id: other_root.to_owned(),
            parent_id: None,
            project_id: "prj_test".to_owned(),
            directory: work_root(&harness),
            title: Some("unrelated".to_owned()),
            agent: Some("engineer".to_owned()),
            model: None,
            metadata: None,
            permissions: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("create unrelated root");
    prompt_session(&harness, other_root, "read-only summary").await;
    assert_eq!(
        harness.sink.count("verification.nudge"),
        2,
        "unrelated session tree must not be nudged for another tree's code edits"
    );
    assert_eq!(harness.model.calls(), 7);
}

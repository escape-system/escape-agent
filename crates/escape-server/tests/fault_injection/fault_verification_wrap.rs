//! Scenario 1 (part 2): wrapped verification corpus (`flock`, `timeout`,
//! `bash -lc`, `sh -c`, `xargs`) recognized and recorded passed for the repo
//! snapshot.

#![cfg(unix)]

use escape_store::NewPlanNode;
use serde_json::json;

use crate::runtime_harness::RuntimeHarness;
use crate::support::*;

#[tokio::test]
async fn wrapped_verification_corpus_records_passed_for_repo_snapshot() {
    let harness = RuntimeHarness::new(
        vec![
            named_tool_script(
                "write",
                "call_write",
                json!({
                    "path": "src/main.rs",
                    "content": "pub fn main() {}\n",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "shell",
                "call_flock",
                json!({"command": "flock verify.lock cargo test --help >/dev/null", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_timeout",
                json!({"command": "timeout 30 cargo test --help >/dev/null", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_bash_lc",
                json!({"command": "bash -lc 'cargo test --help >/dev/null'", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_sh_c",
                json!({"command": "sh -c 'cargo test --help >/dev/null'", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_xargs",
                json!({"command": "echo --help | xargs cargo test >/dev/null", "expectation": expectation()}),
            ),
            text_script("all wrapped verifications passed"),
        ],
        json!({"verify_on_stop": true}),
        |work| {
            std::fs::create_dir_all(work.join("src")).expect("src dir");
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n")
                .expect("cargo");
        },
    )
    .await;
    harness.load_plan_node("pln_wrapped_corpus").await;
    harness.prompt("verify through wrappers").await;
    assert_eq!(harness.model.calls(), 7);
    let repo_root = path(&harness.work);
    let mutations = harness
        .store
        .list_mutations(&repo_root, 10)
        .await
        .expect("mutations");
    assert_eq!(mutations.len(), 1);
    let snapshot = mutations[0].snapshot_hash.clone();
    let verifications = harness
        .store
        .list_verifications(Some(&repo_root), None, None, 20)
        .await
        .expect("verifications");
    assert_eq!(verifications.len(), 5, "{verifications:?}");
    for row in &verifications {
        assert_eq!(row.status, "passed", "{row:?}");
        assert_eq!(row.snapshot_hash, snapshot, "{row:?}");
    }
    let commands: Vec<&str> = verifications
        .iter()
        .map(|row| row.command.as_str())
        .collect();
    for needle in ["flock", "timeout", "bash -lc", "sh -c", "xargs"] {
        assert!(
            commands.iter().any(|command| command.contains(needle)),
            "missing {needle}: {commands:?}"
        );
    }
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    assert_eq!(harness.sink.count("session.execution.succeeded"), 1);
}

impl RuntimeHarness {
    async fn load_plan_node(&self, node_id: &str) {
        let mission = self
            .runtime
            .ensure_active_mission(&self.session, Some("wrapped verification"))
            .await
            .expect("mission");
        self.runtime
            .upsert_plan_node(NewPlanNode {
                id: node_id.to_owned(),
                mission_id: mission.id.clone(),
                title: "verify via wrappers".to_owned(),
                status: "in_progress".to_owned(),
                depends_on: Vec::new(),
                owner_session_id: Some(self.session.clone()),
                parent_id: None,
                created: None,
            })
            .await
            .expect("plan node");
    }
}

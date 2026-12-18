//! Verify-on-stop nudges, spoof rejection, opt-out, step-cap boundaries, and
//! coordinator-managed workers.

use std::sync::Arc;

use escape_llm::Role;
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn verify_on_stop_nudges_when_code_file_changed_without_test() {
    let harness = Harness::new(
        vec![
            // Step 1: LLM writes to a code file (src/main.rs)
            named_tool_script(
                "write",
                "call_write_code",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            // Step 2: LLM tries to stop with text without running tests -> runtime intercepts and nudges
            text_script("I have written the code!"),
            // Step 3: LLM receives verification nudge and runs cargo test via shell
            named_tool_script(
                "shell",
                "call_run_test",
                json!({
                    "command": "cargo test --help >/dev/null",
                    "expectation": expectation(),
                }),
            ),
            // Step 4: LLM summarizes test pass and finishes cleanly
            text_script("Tests passed successfully."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
    )
    .await;

    harness.prompt("implement main function").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 4);

    let requests = harness.model.requests();
    // Request 3 should have received the synthetic verification nudge
    let third_req = &requests[2];
    let nudge_msg = third_req.messages.iter().find(|m| {
        m.role == Role::User
            && m.content.iter().any(|c| match c {
                escape_llm::ContentPart::Text { text } => text.contains("verification evidence"),
                _ => false,
            })
    });
    assert!(
        nudge_msg.is_some(),
        "third request must contain verification nudge"
    );
}

#[tokio::test]
async fn verify_on_stop_stops_after_nudge_cap_if_unverified() {
    let harness = Harness::new(
        vec![
            // Step 1: LLM writes code
            named_tool_script(
                "write",
                "call_write_code",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            // Step 2: LLM tries to stop -> Nudge 1
            text_script("Done without test."),
            // Step 3: LLM tries to stop again -> Nudge 2
            text_script("Still no test."),
            // Step 4: LLM tries to stop again -> Nudge cap reached (2), settles successfully
            text_script("I cannot test right now."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
    )
    .await;

    harness.prompt("implement main function").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 4);
}

#[tokio::test]
async fn verify_on_stop_failed_shell_test_does_not_mark_verified() {
    let harness = Harness::new(
        vec![
            // Step 1: LLM writes code
            named_tool_script(
                "write",
                "call_write_code",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            // Step 2: LLM tries to stop -> Nudge 1
            text_script("Implemented without tests."),
            // Step 3: Verification command exits non-zero -> must NOT count as verified
            named_tool_script(
                "shell",
                "call_fail_test",
                json!({
                    "command": "cargo test --help >/dev/null && false",
                    "expectation": expectation(),
                }),
            ),
            // Step 4: LLM tries to stop after failing test -> Nudge 2 (still unverified)
            text_script("Attempted test run."),
            // Step 5: Passing verification command clears verify_on_stop
            named_tool_script(
                "shell",
                "call_pass_test",
                json!({
                    "command": "cargo test --help >/dev/null",
                    "expectation": expectation(),
                }),
            ),
            // Step 6: LLM finishes cleanly
            text_script("Tests passed after fix."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
    )
    .await;

    harness.prompt("implement main function").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 6);

    let requests = harness.model.requests();
    let fourth_req_nudged = requests[4].messages.iter().any(|m| {
        m.role == Role::User
            && m.content.iter().any(|c| match c {
                escape_llm::ContentPart::Text { text } => text.contains("verification evidence"),
                _ => false,
            })
    });
    assert!(
        fourth_req_nudged,
        "request after failed verification command must still carry verification nudge"
    );
}

#[tokio::test]
async fn verify_on_stop_enabled_by_default_rejects_echo_spoof_and_can_be_disabled() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_write_default",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Done."),
            named_tool_script(
                "shell",
                "call_fake_echo",
                json!({
                    "command": "echo cargo test ok",
                    "expectation": expectation(),
                }),
            ),
            text_script("Faked test with echo."),
            named_tool_script(
                "shell",
                "call_real_test",
                json!({
                    "command": "cargo test --help >/dev/null",
                    "expectation": expectation(),
                }),
            ),
            text_script("Verified for real."),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("implement main").await;
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 6);

    let disabled = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_write_disabled",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Done without verifying."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": false}),
        None,
    )
    .await;

    disabled.prompt("implement main").await;
    assert!(disabled.sink.has("session.execution.succeeded"));
    assert_eq!(disabled.model.calls(), 2);
}

#[tokio::test]
async fn verify_on_stop_skips_penultimate_step_before_hard_limit() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_write_code",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Finished edits; skipping verification at hard cap boundary."),
            text_script("should not reach tool-less step-limit"),
        ],
        Arc::new(AllowAll),
        json!({
            "verify_on_stop": true,
            "agents": { "engineer": { "steps": 2 } }
        }),
        None,
    )
    .await;

    harness.prompt("edit and finish within 2 steps").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert!(
        !harness.sink.has("session.execution.step_limit"),
        "verify_on_stop must not force a tool-less step_limit on step cap"
    );
    assert_eq!(harness.model.calls(), 2);
}

#[tokio::test]
async fn verify_on_stop_skips_coordinator_managed_workers() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_write_worker",
                json!({
                    "path": "src/worker.rs",
                    "content": "pub fn ok() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Worker edits complete; handed off to coordinator builder gate."),
            text_script("should not be nudged"),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({"coordinatorID": "ses_coord_leader"})),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("set coordinatorID");

    harness.prompt("edit worker module only").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(
        harness.model.calls(),
        2,
        "coordinator-managed worker stops cleanly without local verify-nudge"
    );
}

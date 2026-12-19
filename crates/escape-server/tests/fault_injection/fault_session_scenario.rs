//! Scenario 1 (part 1): structured permission denial -> capability preserved
//! -> Wait Manager shell detach -> wrapped verification -> observer ladder ->
//! mission completion/checkpoint.

#![cfg(unix)]

use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use escape_observer::RepairKind;
use escape_types::MissionStatus;
use serde_json::{Value, json};

use crate::server_harness::{ServerHarness, call};
use crate::support::*;

const MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{ "id": "escape", "root": ".", "verification": [] }],
  "livePaths": ["live/**"],
  "services": [{
    "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "dist/app"
  }]
}"#;

fn setup_workspace(work: &std::path::Path) {
    let manifest_dir = work.join(".escape-agent");
    std::fs::create_dir_all(&manifest_dir).expect("manifest dir");
    std::fs::write(manifest_dir.join("workspace.json"), MANIFEST).expect("manifest");
    std::fs::create_dir_all(work.join("src")).expect("src dir");
    std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("cargo");
    std::fs::create_dir_all(work.join("live")).expect("live dir");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn session_scenario_denial_detach_verify_ladder_completion() {
    let harness = ServerHarness::new(
        vec![
            named_tool_script(
                "write",
                "call_write_src",
                json!({
                    "path": "src/main.rs",
                    "content": "pub fn main() {}\n",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "write",
                "call_write_live",
                json!({
                    "path": "live/app.txt",
                    "content": "forbidden-live-write",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "shell",
                "call_detach",
                json!({
                    "command": "echo detach-build",
                    "lane": "fault-detach",
                    "timeout": 60_000,
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "shell",
                "call_verify",
                json!({
                    "command": "flock verify.lock cargo test --help >/dev/null",
                    "timeout": 60_000,
                    "expectation": expectation()
                }),
            ),
            text_script("session scenario complete"),
            text_script("observer steer handled"),
        ],
        json!({"agents": {"engineer": {"steps": 20}}}),
        setup_workspace,
    )
    .await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "run the session scenario").await;

    // Wait Manager foreground shell wait: shell returns promptly on detach.
    let waits = harness.wait_for_waits(&sid, 1).await;
    let wait = &waits[0];
    assert_eq!(wait["kind"], "shell");
    assert_eq!(wait["status"], "foreground");
    assert_eq!(wait["canBackground"], true);
    let wait_id = wait["id"].as_str().expect("wait id").to_owned();
    let job_id = wait["targetID"].as_str().expect("job id").to_owned();
    assert!(job_id.starts_with("job_"), "{job_id}");
    let running = harness.wait_for_running_tool_part(&sid).await;
    assert_eq!(
        running.pointer("/state/metadata/waitID"),
        Some(&json!(wait_id))
    );

    let started = Instant::now();
    let (status, body) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/background"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body:?}");
    assert!(body.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "detach must not block"
    );
    assert_eq!(harness.background(&sid).await, StatusCode::NO_CONTENT);
    let detached = harness.waits(&sid).await;
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0]["status"], "detached");

    // Durable completed tool part keeps the background metadata.
    let deadline = Instant::now() + Duration::from_secs(20);
    let tool_part = loop {
        let found = harness
            .messages(&sid)
            .await
            .into_iter()
            .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
            .flatten()
            .find(|part| {
                part.pointer("/state/metadata/waitID")
                    .and_then(Value::as_str)
                    == Some(wait_id.as_str())
                    && part.pointer("/state/status").and_then(Value::as_str) == Some("completed")
            });
        if let Some(part) = found {
            break part;
        }
        assert!(Instant::now() < deadline, "detached tool part missing");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(
        tool_part.pointer("/state/status"),
        Some(&json!("completed"))
    );
    let meta = tool_part.pointer("/state/metadata").expect("metadata");
    assert_eq!(meta["background"], true);
    assert_eq!(meta["notify"], true);
    assert_eq!(meta["job"], job_id);

    // Release the background job and wait for its durable inbox notification.
    harness.runner.release(1);
    harness.wait_for_job_notification(&job_id).await;
    harness
        .wait_for_assistant_text("session scenario complete")
        .await;

    // Structured denial: reason + alternative, denied live path untouched.
    let denials = harness
        .store
        .list_policy_denied(Some(&sid), None, 10)
        .await
        .expect("denials");
    assert_eq!(denials.len(), 1, "{denials:?}");
    let denial = &denials[0];
    assert_eq!(denial.reason_code, "live_path_protected");
    assert_eq!(denial.action, "fs.write");
    assert_eq!(denial.source, "manifest_live_path");
    let alternative = denial.alternative_json.clone().expect("alternative");
    assert!(alternative.contains("\"job\""), "{alternative}");
    assert!(!harness.work.join("live/app.txt").exists());
    let events = harness
        .store
        .events_after(&sid, 0, 500)
        .await
        .expect("events");
    let policy_event = events
        .iter()
        .find(|event| event.kind == "policy.denied")
        .expect("policy.denied event");
    assert_eq!(policy_event.data["reasonCode"], "live_path_protected");
    assert_eq!(policy_event.data["alternative"]["tool"], "job");
    let serialized = serde_json::to_string(&harness.messages(&sid).await).expect("messages");
    assert!(
        serialized.contains("live_path_protected"),
        "model-visible denial missing"
    );

    // Core capabilities remain listed in the next model request.
    let requests = harness.model.requests();
    assert!(
        requests.len() >= 3,
        "expected at least three model requests"
    );
    let tools = request_tool_names(&requests[2]);
    for core in ["read", "glob", "grep", "code_intel", "shell", "job"] {
        assert!(tools.contains(&core), "core tool {core} missing: {tools:?}");
    }

    // Wrapped verification recorded passed for the repo snapshot.
    let repo_root = path(&harness.work);
    let verifications = harness
        .store
        .list_verifications(Some(&repo_root), None, None, 10)
        .await
        .expect("verifications");
    let passed = verifications
        .iter()
        .find(|row| row.status == "passed" && row.command.contains("flock"))
        .unwrap_or_else(|| panic!("wrapped verification not recorded: {verifications:?}"));
    assert_eq!(passed.scope, "root");
    assert_eq!(passed.source, "shell");
    let mutations = harness
        .store
        .list_mutations(&repo_root, 10)
        .await
        .expect("mutations");
    let mutation = mutations.first().expect("write mutation");
    assert_eq!(passed.snapshot_hash, mutation.snapshot_hash);

    // Observer ladder non-destructive steps apply in order; no destructive
    // repair is needed while progress continues.
    let notify = apply_repair(
        &harness.repair,
        &sid,
        RepairKind::Notify,
        json!({"message": "observer is watching the verification step"}),
    )
    .await;
    assert!(notify.applied, "{notify:?}");
    let steer = apply_repair(
        &harness.repair,
        &sid,
        RepairKind::Steer,
        json!({"text": "keep the wrapped verification command"}),
    )
    .await;
    assert!(steer.applied, "{steer:?}");
    let checkpoint = apply_repair(&harness.repair, &sid, RepairKind::Checkpoint, json!({})).await;
    assert!(checkpoint.applied, "{checkpoint:?}");
    harness
        .runtime
        .wait_idle(&sid, crate::runtime_harness::EVENT_WAIT)
        .await
        .expect("observer steer turn settles");
    let note_kinds = observer_note_repairs(&harness.store, &sid).await;
    assert!(
        note_kinds.iter().any(|kind| kind == "notify"),
        "{note_kinds:?}"
    );
    assert!(
        note_kinds.iter().any(|kind| kind == "steer"),
        "{note_kinds:?}"
    );
    let observer_repair_checkpoints = harness
        .store
        .checkpoints_for_session(&sid, 50)
        .await
        .expect("checkpoints");
    assert!(
        observer_repair_checkpoints
            .iter()
            .any(|row| row.trigger == "observer.repair")
    );

    // Mission completion writes a durable checkpoint.
    let mission = harness
        .runtime
        .active_mission(&sid)
        .await
        .expect("mission query")
        .expect("active mission");
    let completed = harness
        .runtime
        .set_mission_status(
            &mission.id,
            MissionStatus::Completed,
            Some("scenario complete"),
        )
        .await
        .expect("mission completes");
    assert_eq!(completed.status, "completed");
    let checkpoints = harness
        .store
        .checkpoints_for_session(&sid, 100)
        .await
        .expect("checkpoints");
    assert!(
        checkpoints.iter().any(|row| row.trigger == "turn.settle"),
        "turn settle checkpoint missing: {checkpoints:?}"
    );
    assert!(
        checkpoints
            .iter()
            .any(|row| row.trigger == "status" && row.mission_id == mission.id),
        "mission status checkpoint missing: {checkpoints:?}"
    );
    let mission_events = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    assert!(
        mission_events
            .iter()
            .any(|event| event.kind == "mission.status.changed" && event.data["to"] == "completed")
    );
}

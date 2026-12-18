//! Typed mission state across compaction (`docs/34-mission-runtime.md`
//! §5.4.2): the request and summary carry the bounded ledger block, pre/post
//! checkpoints use trigger `compaction`, exactly one started->ended pair is
//! published, and post-compaction instructions/tools rehydrate from the ledger
//! under the effective capability profile.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_store::{Delivery, NewBox, NewInbox, NewPlanNode};
use escape_types::{CapabilityGrant, CapabilityProfile, MessageId};
use serde_json::{Value, json};

use crate::support::*;

fn request_text(request: &escape_llm::LlmRequest) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(escape_llm::ContentPart::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_names(request: &escape_llm::LlmRequest) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn compaction_preserves_typed_mission_state_and_rehydrates_profile() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_mission",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("wrote file"),
            delayed_text_script("## Objective\nhandoff summary", Duration::from_millis(400)),
            text_script("resumed after compaction"),
        ],
        Arc::new(AllowAll),
        json!({"compaction": {"auto": true}, "verify_on_stop": false}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        },
    )
    .await;

    // First turn mutates a file so the durable verification ledger has an
    // unverified repository snapshot, and auto-creates the active mission.
    harness.prompt("write the main file").await;
    assert_eq!(harness.model.calls(), 2);
    assert!(harness.sink.has("session.execution.succeeded"));
    let unverified = harness
        .runtime
        .mission_unverified_states(&harness.session)
        .await;
    assert!(
        !unverified.is_empty(),
        "write tool must produce durable repo snapshot state"
    );
    assert!(
        unverified.iter().any(|repo| {
            repo.dirty_files.iter().any(|file| file == "src/main.rs")
                || repo
                    .unverified_files
                    .iter()
                    .any(|file| file == "src/main.rs")
        }),
        "{unverified:?}"
    );

    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("active mission query")
        .expect("active mission created");
    harness
        .runtime
        .upsert_plan_node(NewPlanNode {
            id: "pln_compaction_node".to_owned(),
            mission_id: mission.id.clone(),
            title: "finish mission compaction".to_owned(),
            status: "in_progress".to_owned(),
            depends_on: Vec::new(),
            owner_session_id: Some(harness.session.clone()),
            parent_id: None,
            created: None,
        })
        .await
        .expect("plan node");
    harness
        .runtime
        .update_mission_capability(
            &mission.id,
            CapabilityProfile {
                version: 1,
                grants: vec![CapabilityGrant {
                    action: "fs.read".to_owned(),
                    paths: None,
                    commands: None,
                }],
                protected_paths: None,
            },
        )
        .await
        .expect("restrict capability profile");
    harness
        .store
        .write_box(
            NewBox {
                root_id: harness.session.clone(),
                owner_session: harness.session.clone(),
                key: "facts".to_owned(),
                title: Some("facts".to_owned()),
                description: Some("stable notes that survive compaction".to_owned()),
                kind: "stable".to_owned(),
                tags: Vec::new(),
                content: "FACT=1".to_owned(),
            },
            false,
        )
        .await
        .expect("stable box");

    // While the compaction summary request is in flight, restore the full
    // mission capability profile in the ledger. The post-compaction request
    // must rehydrate instructions/tools from the ledger and see `write` again.
    let sink = harness.sink.clone();
    let runtime = harness.runtime.clone();
    let mission_id = mission.id.clone();
    let updater = tokio::spawn(async move {
        let deadline = Instant::now() + EVENT_WAIT;
        loop {
            let started = sink
                .events
                .lock()
                .expect("events")
                .iter()
                .any(|event| event.kind == "session.compaction.started");
            if started {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for compaction start"
            );
            tokio::time::sleep(POLL).await;
        }
        runtime
            .update_mission_capability(
                &mission_id,
                escape_runtime::mission::default_capability_profile(),
            )
            .await
            .expect("restore full profile");
    });

    let big = "a".repeat(360_000);
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({"text": big, "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue oversized prompt");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");
    updater.await.expect("profile updater joined");

    assert_eq!(harness.model.calls(), 4, "2 first turn + summary + resumed");

    let requests = harness.model.requests();
    let compaction_requests: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, request)| request_text(request).contains("<mission-state>"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        compaction_requests.len(),
        1,
        "exactly one compaction request carries the mission state block"
    );
    let compaction_request = &requests[compaction_requests[0]];
    let compaction_prompt = request_text(compaction_request);
    for needle in [
        "model and variant",
        "open goals (id, status, criteria and next step)",
        "<boxes",
        "[stable] facts",
        "<mission-state>",
        mission.id.as_str(),
        "pln_compaction_node",
        "\"capabilityProfile\"",
        "\"repoRoot\"",
        "src/main.rs",
        "\"snapshotHash\"",
        "\"extensionsRemaining\"",
        "\"checkpoints\"",
        "\"activeWaits\"",
        "\"constraints\"",
        "\"objective\"",
    ] {
        assert!(
            compaction_prompt.contains(needle),
            "compaction request missing {needle:?}:\n{compaction_prompt}"
        );
    }
    assert!(
        !compaction_prompt.contains("FACT=1"),
        "box content must stay indexed, not inlined"
    );
    assert!(
        !tool_names(compaction_request).contains(&"write"),
        "pre-compaction turn uses the restricted profile"
    );

    let rows: Vec<Value> = harness
        .messages()
        .await
        .into_iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .collect();
    assert_eq!(rows.len(), 1, "exactly one compaction row");
    let row = &rows[0];
    assert_eq!(row["status"], "completed");
    assert_eq!(row["trigger"], "guard");
    let state = &row["missionState"];
    assert_eq!(state["schemaVersion"], 1, "{state}");
    assert_eq!(state["missionID"], mission.id);
    assert_eq!(state["objective"], "write the main file");
    assert_eq!(state["constraints"], json!([]));
    assert!(
        state["plan"]["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|node| node["id"] == "pln_compaction_node")),
        "compaction row carries the plan DAG: {state}"
    );
    assert_eq!(state["plan"]["currentNodeID"], "pln_compaction_node");
    assert!(
        state["capabilityProfile"]["grants"]
            .as_array()
            .is_some_and(|grants| grants.len() == 1 && grants[0]["action"] == "fs.read"),
        "compaction row carries the effective capability profile: {state}"
    );
    assert!(
        state["repos"].as_array().is_some_and(|repos| {
            !repos.is_empty()
                && repos.iter().any(|repo| {
                    repo["repoRoot"].is_string()
                        && repo["snapshotHash"].is_string()
                        && repo.get("unverifiedFiles").is_some()
                })
        }),
        "compaction row carries repo snapshots/unverified state: {state}"
    );
    assert!(
        state["budget"].get("stepsUsed").is_some()
            && state["budget"].get("stepCap").is_some()
            && state["budget"].get("extensionsRemaining").is_some()
            && state["budget"].get("maxAutoExtensions").is_some(),
        "compaction row carries budget remaining: {state}"
    );
    assert!(
        state["checkpoints"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["trigger"] == "turn.settle")),
        "compaction row lists durable checkpoints: {state}"
    );
    assert!(
        state["activeWaits"].is_array(),
        "compaction row carries active waits: {state}"
    );

    assert_eq!(harness.sink.count("session.compaction.started"), 1);
    assert_eq!(harness.sink.count("session.compaction.ended"), 1);
    assert_eq!(harness.sink.count("session.compaction.failed"), 0);
    let started = &harness.sink.data("session.compaction.started")[0];
    let ended = &harness.sink.data("session.compaction.ended")[0];
    assert_eq!(started["trigger"], "guard");
    assert_eq!(ended["trigger"], "guard");
    assert_eq!(started["inputID"], row["id"]);
    assert_eq!(ended["inputID"], row["id"]);

    let checkpoints = harness
        .store
        .checkpoints_for_session(&harness.session, 64)
        .await
        .expect("checkpoints");
    let compaction_checkpoints: Vec<&escape_store::StoredCheckpoint> = checkpoints
        .iter()
        .filter(|row| row.trigger == "compaction")
        .collect();
    assert_eq!(
        compaction_checkpoints.len(),
        2,
        "pre and post compaction checkpoints are durable: {checkpoints:?}"
    );
    assert_ne!(
        compaction_checkpoints[0].id, compaction_checkpoints[1].id,
        "pre and post checkpoints are distinct rows"
    );
    for checkpoint in &compaction_checkpoints {
        assert_eq!(checkpoint.state["trigger"], "compaction");
        assert_eq!(checkpoint.mission_id, mission.id);
        assert!(checkpoint.state["capabilityProfile"].is_object());
        assert!(
            checkpoint.state["plan"]["nodes"]
                .as_array()
                .is_some_and(|nodes| nodes.iter().any(|node| node["id"] == "pln_compaction_node"))
        );
    }

    let resumed = requests.last().expect("resumed request");
    let resumed_tools = tool_names(resumed);
    assert!(
        resumed_tools.contains(&"write"),
        "post-compaction tool list rehydrates from the ledger profile: {resumed_tools:?}"
    );
    assert!(
        !resumed
            .system
            .join("\n")
            .contains("[Mission Capability Profile]"),
        "post-compaction instructions drop the narrowed-profile block after restore"
    );
    assert!(
        request_text(resumed).contains("handoff summary"),
        "resumed request runs from the compacted summary"
    );
    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    assert!(
        assistants.iter().any(|message| {
            message["content"].as_array().is_some_and(|parts| {
                parts.iter().any(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.contains("resumed after compaction"))
                })
            })
        }),
        "the turn resumes and finishes after compaction"
    );
    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session row")
        .expect("session exists");
    assert_eq!(session["outcome"], "succeeded");
}

//! Mission-aware step budget (`docs/34-mission-runtime.md` §5.4.1): extension
//! beyond the base policy while plan nodes are open and progress continues,
//! `maxSteps` clamping, thrash stop preservation, and replay across restart.

use std::sync::Arc;
use std::time::Duration;

use escape_store::{NewEvent, NewPlanNode};
use serde_json::{Value, json};

use crate::support::*;

const BASE_GRANT: &str = "session.execution.step_extended";
const MISSION_GRANT: &str = "session.execution.mission_step_extended";

fn reads(paths: &[&str]) -> Vec<Script> {
    paths
        .iter()
        .enumerate()
        .map(|(index, path)| {
            tool_script(
                &format!("call_{index}"),
                json!({"path": path, "expectation": expectation()}),
            )
        })
        .collect()
}

async fn mission_with_open_plan(
    harness: &Harness,
    node_id: &str,
    status: &str,
    budget: Value,
) -> escape_store::MissionRow {
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("mission step budget"))
        .await
        .expect("active mission");
    harness
        .runtime
        .upsert_plan_node(NewPlanNode {
            id: node_id.to_owned(),
            mission_id: mission.id.clone(),
            title: "finish the mission plan".to_owned(),
            status: status.to_owned(),
            depends_on: Vec::new(),
            owner_session_id: Some(harness.session.clone()),
            parent_id: None,
            created: None,
        })
        .await
        .expect("plan node");
    harness
        .runtime
        .update_mission_budget(&mission.id, budget)
        .await
        .expect("mission budget");
    mission
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mission_extension_extends_mid_plan_on_progress() {
    // Base policy: steps 10, extension 2, max_extensions 1 -> one base grant
    // (cap 12). Mission budget: maxAutoExtensions 1, maxSteps 16 -> one
    // mission grant of 2 (cap 14), then the hard cap stops the turn.
    let mut scripts = reads(&["hello.txt"; 15]);
    scripts.push(text_script("wrapping up"));
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({
            "agents": {"engineer": {"steps": 10}},
            "step_budget": {"extension_steps": 2, "max_extensions": 1}
        }),
        None,
    )
    .await;
    let mission = mission_with_open_plan(
        &harness,
        "pln_progress",
        "in_progress",
        json!({"maxAutoExtensions": 1, "maxSteps": 16}),
    )
    .await;

    harness.prompt("extend the plan on progress").await;

    assert_eq!(harness.model.calls(), 15, "14 tool steps + 1 final call");
    let base = harness.sink.data(BASE_GRANT);
    assert_eq!(base.len(), 1, "one base-policy grant: {base:?}");
    assert_eq!(base[0]["steps"], 2);
    assert_eq!(base[0]["totalSteps"], 12);
    assert_eq!(base[0]["grantIndex"], 1);
    assert_eq!(base[0]["reason"], "recent tool progress");
    assert!(base[0].get("missionID").is_none());

    let mission_grants = harness.sink.data(MISSION_GRANT);
    assert_eq!(
        mission_grants.len(),
        1,
        "one mission grant: {mission_grants:?}"
    );
    let grant = &mission_grants[0];
    let mut keys: Vec<&str> = grant
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "grantIndex",
            "missionID",
            "reason",
            "sessionID",
            "steps",
            "totalSteps"
        ]
    );
    assert_eq!(grant["sessionID"], harness.session);
    assert_eq!(grant["missionID"], mission.id);
    assert_eq!(grant["steps"], 2);
    assert_eq!(grant["totalSteps"], 14);
    assert_eq!(grant["grantIndex"], 2);
    assert_eq!(grant["reason"], "mission plan progress");

    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(step_limit[0]["steps"], 14);

    let logged = harness
        .store
        .events_after(&harness.session, 0, 2_000)
        .await
        .expect("event log");
    assert_eq!(
        logged
            .iter()
            .filter(|event| event.kind == MISSION_GRANT)
            .count(),
        1,
        "the mission grant is durable exactly once"
    );

    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("step_limit checkpoint");
    assert_eq!(checkpoint.trigger, "step_limit");
    assert_eq!(checkpoint.step, Some(14));
    assert_eq!(checkpoint.state["schemaVersion"], 1);
    assert_eq!(checkpoint.state["trigger"], "step_limit");
    assert!(
        checkpoint.state["plan"]["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|node| node["id"] == "pln_progress")),
        "checkpoint carries the plan DAG: {}",
        checkpoint.state
    );
    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session row")
        .expect("session exists");
    assert_eq!(session["outcome"], "step_limit");
}

#[tokio::test]
async fn mission_extension_clamps_to_max_steps() {
    // Base extensions are disabled (`max_extensions: 0`), so the only grant is
    // the mission extension: extension_steps 5 clamped to the remaining
    // maxSteps (13 - 10 = 3), and a single grant even though maxAutoExtensions
    // allows two.
    let scripts = reads(&["hello.txt"; 14]);
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({
            "agents": {"engineer": {"steps": 10}},
            "step_budget": {"extension_steps": 5, "max_extensions": 0}
        }),
        None,
    )
    .await;
    let mission = mission_with_open_plan(
        &harness,
        "pln_capped",
        "pending",
        json!({"maxAutoExtensions": 2, "maxSteps": 13}),
    )
    .await;

    harness.prompt("clamp to mission maxSteps").await;

    assert_eq!(harness.model.calls(), 14, "13 tool steps + 1 final call");
    let mission_grants = harness.sink.data(MISSION_GRANT);
    assert_eq!(mission_grants.len(), 1, "{mission_grants:?}");
    assert_eq!(mission_grants[0]["missionID"], mission.id);
    assert_eq!(mission_grants[0]["steps"], 3);
    assert_eq!(mission_grants[0]["totalSteps"], 13);
    assert_eq!(mission_grants[0]["reason"], "mission plan progress");
    assert!(harness.sink.data(BASE_GRANT).is_empty());

    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(step_limit[0]["steps"], 13);
}

#[tokio::test]
async fn mission_extension_does_not_override_thrashing_with_open_plan() {
    let mut paths: Vec<&str> = Vec::new();
    for _ in 0..5 {
        paths.push("missing.txt");
        paths.push("hello.txt");
    }
    let mut scripts = reads(&paths);
    scripts.push(text_script("summarising the failures"));
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({"agents": {"engineer": {"steps": 10}}}),
        None,
    )
    .await;
    let mission = mission_with_open_plan(
        &harness,
        "pln_thrash",
        "in_progress",
        json!({"maxAutoExtensions": 2}),
    )
    .await;

    harness.prompt("keep trying").await;

    assert_eq!(harness.model.calls(), 11);
    assert_eq!(harness.sink.count("session.tool.failed"), 5);
    assert!(
        harness.sink.data(BASE_GRANT).is_empty(),
        "base policy must not extend a thrashing turn"
    );
    assert!(
        harness.sink.data(MISSION_GRANT).is_empty(),
        "mission extension must not override thrash detection"
    );
    let logged = harness
        .store
        .events_after(&harness.session, 0, 1_000)
        .await
        .expect("event log");
    assert!(
        !logged.iter().any(|event| event.kind == MISSION_GRANT),
        "no durable mission grant on thrash"
    );
    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(step_limit[0]["steps"], 10);
    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("step_limit checkpoint");
    assert_eq!(checkpoint.trigger, "step_limit");
    assert_eq!(checkpoint.step, Some(10));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn restarted_turn_replays_mission_grants_without_double_grant() {
    let mut scripts = reads(&["hello.txt"; 21]);
    scripts.push(text_script("done"));
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({
            "agents": {"engineer": {"steps": 10}},
            "step_budget": {"extension_steps": 5, "max_extensions": 1}
        }),
        None,
    )
    .await;
    let mission = mission_with_open_plan(
        &harness,
        "pln_replay",
        "in_progress",
        json!({"maxAutoExtensions": 1}),
    )
    .await;
    // Model a process killed mid-turn: open execution plus the base and mission
    // grants it had already committed, and no terminal event.
    let now = escape_types::now_millis();
    harness
        .store
        .append_event(NewEvent {
            id: "evt_c4a_started".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: "session.execution.started".to_owned(),
            data: json!({"sessionID": harness.session}),
            durable: true,
            version: 1,
            created: now,
        })
        .await
        .expect("started event");
    harness
        .store
        .append_event(NewEvent {
            id: "evt_c4a_base_grant".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: BASE_GRANT.to_owned(),
            data: json!({
                "sessionID": harness.session,
                "steps": 5,
                "totalSteps": 15,
                "grantIndex": 1,
                "reason": "recent tool progress"
            }),
            durable: true,
            version: 1,
            created: now + 1,
        })
        .await
        .expect("base grant");
    harness
        .store
        .append_event(NewEvent {
            id: "evt_c4a_mission_grant".to_owned(),
            aggregate_id: harness.session.clone(),
            kind: MISSION_GRANT.to_owned(),
            data: json!({
                "sessionID": harness.session,
                "missionID": mission.id,
                "steps": 5,
                "totalSteps": 20,
                "grantIndex": 2,
                "reason": "mission plan progress"
            }),
            durable: true,
            version: 1,
            created: now + 2,
        })
        .await
        .expect("mission grant");

    let runtime = harness.restart();
    runtime.start().await.expect("start after crash");
    harness.enqueue("resume the mission").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, Duration::from_secs(60))
        .await
        .expect("idle");

    assert_eq!(
        harness.model.calls(),
        21,
        "20 inherited steps plus the final call"
    );
    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(
        step_limit[0]["steps"], 20,
        "both recorded grants replay into the effective cap"
    );
    let durable_grants = harness
        .store
        .events_after(&harness.session, 0, 2_000)
        .await
        .expect("event log")
        .into_iter()
        .filter(|event| event.kind == MISSION_GRANT || event.kind == BASE_GRANT)
        .count();
    assert_eq!(
        durable_grants, 2,
        "restart must not append a duplicate base or mission grant"
    );
    assert_eq!(
        harness.sink.count(MISSION_GRANT),
        0,
        "no new mission extension was emitted on replay"
    );
    assert_eq!(harness.sink.count(BASE_GRANT), 0);
}

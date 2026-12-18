//! Mission HTTP routes: GET status/plan/unverified/checkpoint and POST manual
//! checkpoint (`docs/34-mission-runtime.md` §5.1.5, §8.1).

use axum::http::{Method, StatusCode};
use escape_store::{NewMission, NewMissionEvent, NewPlanNode};
use escape_types::{EventId, now_millis};
use serde_json::{Value, json};

use crate::mission_support::wait_for;
use crate::waits_events::{text_events, tool_events};
use crate::waits_support::{WaitHarness, call};

#[tokio::test]
async fn get_mission_after_turn_and_manual_checkpoint_roundtrip() {
    let harness = WaitHarness::new(vec![text_events("mission answered")]).await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "ship the mission route").await;
    let mission = wait_for("active mission", || async {
        harness
            .store
            .active_mission(&sid)
            .await
            .expect("active mission query")
    })
    .await;
    wait_for("turn.settle checkpoint", || async {
        harness
            .store
            .latest_checkpoint(&mission.id)
            .await
            .expect("checkpoint query")
    })
    .await;

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{sid}/mission"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("mission body");
    let view = body["mission"].as_object().expect("mission object");
    assert_eq!(view["id"], mission.id);
    assert_eq!(view["rootSessionID"], sid);
    assert_eq!(view["status"], "active");
    assert_eq!(view["objective"], "ship the mission route");
    assert_eq!(view["constraints"], json!([]));
    assert_eq!(view["capabilityProfile"]["version"], 1);
    assert_eq!(
        view["capabilityProfile"]["grants"]
            .as_array()
            .expect("grants")
            .len(),
        9
    );
    assert_eq!(view["budget"]["maxAutoExtensions"], 2);
    assert!(view["created"].as_i64().is_some());
    assert!(view["updated"].as_i64().is_some());
    assert!(view.get("parentMissionID").is_none());
    assert_eq!(body["plan"], json!({"nodes": []}));
    assert_eq!(body["unverified"], json!([]));
    assert!(!body.to_string().contains("null"));
    let checkpoint = body["checkpoint"].as_object().expect("checkpoint");
    let checkpoint_id = checkpoint["id"].as_str().expect("checkpoint id");
    assert!(checkpoint_id.starts_with("chk_"));
    assert_eq!(checkpoint["trigger"], "turn.settle");
    assert!(checkpoint["created"].as_i64().is_some());
    assert!(checkpoint.get("step").is_none());

    let (status, posted) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/mission/checkpoint"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{posted:?}");
    let posted = posted.expect("manual checkpoint body");
    let manual_id = posted["id"].as_str().expect("manual id");
    assert!(manual_id.starts_with("chk_"));
    assert_eq!(posted["trigger"], "manual");
    assert!(posted["created"].as_i64().is_some());

    let stored = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("manual checkpoint row");
    assert_eq!(stored.id, manual_id);
    assert_eq!(stored.trigger, "manual");
    assert_eq!(stored.mission_id, mission.id);
    let events = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    let created = events
        .iter()
        .find(|event| event.kind == "checkpoint.created" && event.data["checkpointID"] == manual_id)
        .expect("checkpoint.created mirrored with missionID");
    assert_eq!(created.data["missionID"], mission.id);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mission_route_covers_plan_unverified_and_child_sessions() {
    let harness = WaitHarness::new(vec![
        tool_events(&[(
            "call_route_write",
            "write",
            json!({"path": "main.rs", "content": "fn main() {}\n"}),
        )]),
        text_events("wrote the file"),
        text_events("still unverified"),
        text_events("nudge cap reached"),
    ])
    .await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "write then report").await;
    let mission = wait_for("active mission", || async {
        harness
            .store
            .active_mission(&sid)
            .await
            .expect("active mission query")
    })
    .await;
    let checkpoint = wait_for("turn.settle checkpoint", || async {
        harness
            .store
            .latest_checkpoint(&mission.id)
            .await
            .expect("checkpoint query")
            .filter(|row| row.trigger == "turn.settle")
    })
    .await;
    assert_eq!(checkpoint.trigger, "turn.settle");

    // Seed a small plan DAG through the store repository.
    let created = now_millis();
    for (id, title, status, deps) in [
        ("pln_route_root", "Root node", "in_progress", vec![]),
        (
            "pln_route_child",
            "Child node",
            "pending",
            vec!["pln_route_root"],
        ),
    ] {
        harness
            .store
            .upsert_plan_node(
                NewPlanNode {
                    id: id.to_owned(),
                    mission_id: mission.id.clone(),
                    title: title.to_owned(),
                    status: status.to_owned(),
                    depends_on: deps.into_iter().map(str::to_owned).collect(),
                    owner_session_id: None,
                    parent_id: None,
                    created: None,
                },
                &EventId::new().into_inner(),
                created,
            )
            .await
            .expect("plan node");
    }

    let child = harness.create_child("ses_mission_route_child").await;
    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{child}/mission"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("child mission body");
    assert_eq!(body["mission"]["id"], mission.id);
    assert_eq!(body["mission"]["rootSessionID"], sid);
    let nodes = body["plan"]["nodes"].as_array().expect("plan nodes");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["id"], "pln_route_root");
    assert_eq!(nodes[0]["title"], "Root node");
    assert_eq!(nodes[0]["status"], "in_progress");
    assert_eq!(nodes[0]["dependsOn"], json!([]));
    assert_eq!(nodes[1]["id"], "pln_route_child");
    assert_eq!(nodes[1]["dependsOn"], json!(["pln_route_root"]));
    assert_eq!(
        nodes[0].as_object().expect("node").len(),
        4,
        "plan node wire shape is id/title/status/dependsOn"
    );

    let unverified = body["unverified"].as_array().expect("unverified");
    assert_eq!(unverified.len(), 1, "{unverified:?}");
    let work = harness.work.to_string_lossy().into_owned();
    assert_eq!(unverified[0]["repoRoot"], work);
    assert!(
        unverified[0]["snapshotHash"]
            .as_str()
            .is_some_and(|hash| !hash.is_empty())
    );
    assert_eq!(unverified[0]["files"], json!(["main.rs"]));
    assert!(unverified[0].get("failedVerifications").is_none());
    assert!(body["checkpoint"].as_object().is_some());
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mission_without_checkpoint_or_unverified_omits_optionals() {
    let harness = WaitHarness::new(vec![]).await;
    let sid = harness.session.clone();
    let mission_id = escape_types::MissionId::new().into_inner();
    let created = now_millis();
    let profile = escape_runtime::mission::default_capability_profile();
    let budget = escape_runtime::mission::default_budget();
    let data = json!({
        "missionID": mission_id,
        "rootSessionID": sid,
        "status": "active",
        "objective": "seeded mission",
        "constraints": [],
        "capabilityProfile": profile,
        "budget": budget,
    });
    harness
        .store
        .create_mission(
            NewMission {
                id: mission_id.clone(),
                root_session_id: sid.clone(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "seeded mission".to_owned(),
                constraints: Vec::new(),
                capability_profile: serde_json::to_value(&profile).expect("profile json"),
                budget,
                created,
            },
            NewMissionEvent {
                id: EventId::new().into_inner(),
                kind: "mission.created".to_owned(),
                created,
                session_id: Some(sid.clone()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data,
            },
        )
        .await
        .expect("mission seeded");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{sid}/mission"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("mission body");
    assert_eq!(body["mission"]["id"], mission_id);
    assert_eq!(body["mission"]["objective"], "seeded mission");
    assert!(body["mission"].get("parentMissionID").is_none());
    assert_eq!(body["plan"], json!({"nodes": []}));
    assert_eq!(body["unverified"], json!([]));
    assert!(body.get("checkpoint").is_none(), "no checkpoint yet");
    assert!(!body.to_string().contains("null"));

    let (status, posted) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/mission/checkpoint"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{posted:?}");
    let posted = posted.expect("checkpoint body");
    assert_eq!(posted["trigger"], "manual");
    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{sid}/mission"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = body.expect("mission body");
    let checkpoint: &Value = &body["checkpoint"];
    assert_eq!(checkpoint["id"], posted["id"]);
    assert_eq!(checkpoint["trigger"], "manual");
    assert!(checkpoint.get("step").is_none());
}

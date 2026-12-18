//! Session Audit HTTP route (`GET /api/session/{sid}/audit`): report shape,
//! tree/session scope, since filter, warnings, auth and error statuses.

use axum::http::{Method, StatusCode};
use escape_store::{NewEvent, NewMission, NewMissionEvent, NewRepair, PolicyDeniedRow};
use serde_json::{Value, json};

use crate::waits_support::{WaitHarness, call};

fn assert_no_nulls(value: &Value) {
    match value {
        Value::Null => panic!("wire JSON must omit optionals, found null"),
        Value::Array(items) => items.iter().for_each(assert_no_nulls),
        Value::Object(map) => map.values().for_each(assert_no_nulls),
        _ => {}
    }
}

async fn append_event(
    harness: &WaitHarness,
    id: &str,
    session: &str,
    kind: &str,
    data: Value,
    created: i64,
) {
    harness
        .store
        .append_event(NewEvent {
            id: id.to_owned(),
            aggregate_id: session.to_owned(),
            kind: kind.to_owned(),
            data,
            durable: true,
            version: 1,
            created,
        })
        .await
        .expect("event");
}

async fn seed_policy(harness: &WaitHarness, id: &str, session: &str, created: i64) {
    harness
        .store
        .insert_policy_denied(PolicyDeniedRow {
            id: id.to_owned(),
            mission_id: None,
            session_id: session.to_owned(),
            actor_agent: Some("engineer".to_owned()),
            tool_call_id: None,
            tool: Some("write".to_owned()),
            action: "fs.write".to_owned(),
            resource: "web/dist/app.js".to_owned(),
            reason_code: "live_path_protected".to_owned(),
            alternative_json: Some(
                json!({"kind":"tool","description":"Use Safe deploy","tool":"job"}).to_string(),
            ),
            source: "manifest_live_path".to_owned(),
            message: "protected".to_owned(),
            created,
        })
        .await
        .expect("policy denied");
}

#[allow(clippy::too_many_lines)]
async fn seed_audit_data(harness: &WaitHarness) -> String {
    let root = harness.session.clone();
    let child = harness.create_child("ses_audit_child").await;
    let work = harness.work.to_string_lossy().into_owned();
    std::fs::create_dir_all(harness.work.join(".escape-agent")).expect("manifest dir");
    std::fs::write(
        harness.work.join(".escape-agent/workspace.json"),
        json!({
            "version": 1,
            "budgets": {"diskMinFreeGb": 1_000_000, "targetDir": "target"}
        })
        .to_string(),
    )
    .expect("manifest");
    std::fs::create_dir_all(harness.work.join("src")).expect("src");
    std::fs::write(harness.work.join("src/lib.rs"), "pub fn x() {}\n").expect("file");

    seed_policy(harness, "evt_pol_1", &root, 1_000).await;
    seed_policy(harness, "evt_pol_2", &root, 2_000).await;
    seed_policy(harness, "evt_pol_child", &child, 1_500).await;

    append_event(
        harness,
        "evt_mut",
        &root,
        "mutation.recorded",
        json!({
            "sessionID": root,
            "tool": "write",
            "action": "fs.write",
            "repoRoot": work,
            "snapshotHash": "sha",
            "files": ["src/lib.rs"]
        }),
        2_100,
    )
    .await;
    append_event(
        harness,
        "evt_ver",
        &root,
        "verification.recorded",
        json!({
            "sessionID": root,
            "id": "ver_http_1",
            "repoRoot": work,
            "snapshotHash": "sha-other",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "failed",
            "exitCode": 101,
            "durationMs": 1200
        }),
        2_200,
    )
    .await;
    append_event(
        harness,
        "evt_step",
        &root,
        "session.step.ended",
        json!({"sessionID": root, "tokens": {"input": 150, "output": 25}}),
        2_300,
    )
    .await;
    append_event(
        harness,
        "evt_limit",
        &root,
        "session.execution.step_limit",
        json!({"sessionID": root, "steps": 12}),
        2_400,
    )
    .await;

    harness
        .store
        .record_repair(NewRepair {
            id: "rep_http_1".to_owned(),
            root_id: root.clone(),
            target_id: "call_1".to_owned(),
            kind: "cancel_tool".to_owned(),
            reason: "audit".to_owned(),
            args_hash: "h".to_owned(),
            attempt: 1,
            time_created: 2_500,
        })
        .await
        .expect("repair");
    harness
        .store
        .insert_checkpoint(escape_store::StoredCheckpoint {
            id: "chk_http_1".to_owned(),
            mission_id: "mis_http".to_owned(),
            session_id: root.clone(),
            trigger: "turn.settle".to_owned(),
            step: None,
            state: json!({}),
            created: 2_600,
        })
        .await
        .expect("checkpoint");

    harness
        .store
        .save_job(&json!({
            "id": "job_http_wait",
            "kind": "command",
            "lane": "cargo:audit",
            "queuedMs": 1_000,
            "startedMs": 121_000,
            "state": {"state": "succeeded"},
            "notifySessionId": root
        }))
        .await
        .expect("job");

    harness
        .store
        .create_mission(
            NewMission {
                id: "mis_http".to_owned(),
                root_session_id: root.clone(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "audit http".to_owned(),
                constraints: Vec::new(),
                capability_profile: json!({"version": 1, "grants": []}),
                budget: json!({}),
                created: 900,
            },
            NewMissionEvent {
                id: "evt_mission_http".to_owned(),
                kind: "mission.created".to_owned(),
                created: 900,
                session_id: Some(root.clone()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data: json!({
                    "missionID": "mis_http",
                    "rootSessionID": root,
                    "status": "active",
                    "objective": "audit http",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {}
                }),
            },
        )
        .await
        .expect("mission");
    for (id, kind, created, data) in [
        (
            "evt_w_reg",
            "wait.registered",
            1_100,
            json!({"sessionID": root, "wait": {"id": "wait_1"}}),
        ),
        (
            "evt_w_det",
            "wait.detached",
            1_200,
            json!({"sessionID": root, "wait": {"id": "wait_1"}}),
        ),
        (
            "evt_w_bg",
            "wait.background_requested",
            1_300,
            json!({"sessionID": root, "detachedWaitIDs": ["wait_1"], "noop": false}),
        ),
    ] {
        harness
            .store
            .append_mission_event(
                "mis_http",
                NewMissionEvent {
                    id: id.to_owned(),
                    kind: kind.to_owned(),
                    created,
                    session_id: Some(root.clone()),
                    actor_session_id: None,
                    repo_root: None,
                    snapshot_hash: None,
                    data,
                },
            )
            .await
            .expect("mission event");
    }
    root
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn audit_route_returns_report_tree_session_since_and_errors() {
    let harness = WaitHarness::new(vec![]).await;
    let root = seed_audit_data(&harness).await;
    let child = "ses_audit_child";

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{root}/audit"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("audit body");
    assert_eq!(body["sessionID"], root);
    assert_eq!(body["scope"], "tree");
    assert!(body["generated"].as_i64().is_some());
    assert_eq!(body["policy"]["denials"], 3);
    assert_eq!(body["policy"]["byReason"]["live_path_protected"], 3);
    assert_eq!(
        body["policy"]["recent"][0]["alternative"]["tool"],
        json!("job")
    );
    assert_eq!(body["verify"]["nudges"], 0);
    assert_eq!(body["verify"]["recent"][0]["id"], "ver_http_1");
    assert_eq!(
        body["verify"]["unverified"][0]["files"],
        json!(["src/lib.rs"])
    );
    assert_eq!(body["background"]["requests"], 1);
    assert_eq!(body["background"]["detachedWaits"], 1);
    assert_eq!(body["background"]["foregroundWaits"], 0);
    assert_eq!(body["observer"]["cancellations"], 1);
    assert_eq!(body["observer"]["repairs"]["cancelTool"], 1);
    assert_eq!(body["observer"]["checkpoints"], 1);
    assert_eq!(body["jobs"]["succeeded"], 1);
    assert_eq!(body["jobs"]["lockWaitMs"]["max"], 120_000);
    assert_eq!(body["jobs"]["longestWait"]["jobID"], "job_http_wait");
    assert_eq!(body["usage"]["steps"]["total"], 1);
    assert_eq!(body["usage"]["steps"]["limitHits"], 1);
    assert_eq!(body["usage"]["tokens"]["input"], 150);
    assert_eq!(
        body["usage"]["tokens"]["bySession"][root.as_str()]["output"],
        25
    );
    assert!(body["resources"]["diskFreeBytes"].is_u64());
    assert!(body["resources"]["ramAvailableBytes"].is_u64());
    assert!(body["resources"]["activeTargetDirs"].is_array());
    let codes: Vec<&str> = body["warnings"]
        .as_array()
        .expect("warnings")
        .iter()
        .map(|warning| warning["code"].as_str().unwrap_or_default())
        .collect();
    assert!(codes.contains(&"policy_denial_pattern"), "{codes:?}");
    assert!(codes.contains(&"observer_cancellations"), "{codes:?}");
    assert!(codes.contains(&"job_lock_wait"), "{codes:?}");
    assert!(codes.contains(&"resources_low"), "{codes:?}");
    assert!(codes.contains(&"unverified_changes"), "{codes:?}");
    assert!(codes.contains(&"step_limit_hits"), "{codes:?}");
    assert_no_nulls(&body);

    let (status, session_body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{root}/audit?scope=session"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session_body:?}");
    let session_body = session_body.expect("session audit");
    assert_eq!(session_body["scope"], "session");
    assert_eq!(session_body["policy"]["denials"], 2);

    let (status, child_body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{child}/audit?scope=session"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{child_body:?}");
    let child_body = child_body.expect("child audit");
    assert_eq!(child_body["sessionID"], child);
    assert_eq!(child_body["policy"]["denials"], 1);

    let (status, since_body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{root}/audit?scope=tree&since=1500"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{since_body:?}");
    let since_body = since_body.expect("since audit");
    assert_eq!(since_body["policy"]["denials"], 2);
    assert_eq!(since_body["background"]["requests"], 0);

    let (status, missing) = call(
        &harness.app,
        Method::GET,
        "/api/session/ses_missing/audit",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing:?}");
    assert_eq!(missing.expect("missing")["_tag"], "SessionNotFoundError");

    for query in ["scope=bogus", "since=abc"] {
        let (status, bad) = call(
            &harness.app,
            Method::GET,
            &format!("/api/session/{root}/audit?{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {bad:?}");
        assert_eq!(bad.expect("bad query")["_tag"], "SchemaError");
    }
}

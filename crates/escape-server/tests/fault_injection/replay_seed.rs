//! Incident fixture seeding into temp SQLite and replay through the real Session
//! Audit builder.

use std::path::Path;
use std::sync::Arc;

use escape_runtime::audit::{
    AuditScope, ResourceAvailability, ResourceProbe, SessionAuditOptions,
    build_session_audit_report,
};
use escape_store::{
    NewEvent, NewMessage, NewMission, NewMissionEvent, NewRepair, NewSession, NewSessionTree, Store,
};
use serde_json::{Value, json};

use crate::replay_fold::{FoldMetrics, MISSION, ROOT, fold_records};
use crate::support::path;

struct HighProbe;

impl ResourceProbe for HighProbe {
    fn probe(&self, _path: &Path) -> ResourceAvailability {
        ResourceAvailability {
            disk_free_bytes: Some(100 * 1024 * 1024 * 1024),
            ram_available_bytes: Some(16 * 1024 * 1024 * 1024),
        }
    }
}

async fn seed_store(records: &[Value], work: &Path) -> Arc<Store> {
    let store = Arc::new(
        Store::open(work.join("fixture.db"))
            .await
            .expect("fixture store"),
    );
    for record in records {
        if record["record"] != "session" {
            continue;
        }
        let id = record["id"].as_str().unwrap_or_default();
        let parent_id = record["parentID"].as_str();
        store
            .create_session_with_tree(
                NewSession {
                    id: id.to_owned(),
                    parent_id: parent_id.map(str::to_owned),
                    project_id: "prj_fixture".to_owned(),
                    directory: path(work),
                    title: Some(id.to_owned()),
                    agent: record["agent"].as_str().map(str::to_owned),
                    model: Some(json!({"providerID": "test", "id": "alpha"})),
                    metadata: None,
                    permissions: None,
                    time_created: record["created"].as_i64().unwrap_or(0),
                },
                NewSessionTree {
                    root_id: ROOT.to_owned(),
                    depth: if parent_id.is_some() { 1 } else { 0 },
                    role: if parent_id.is_some() {
                        "subagent"
                    } else {
                        "primary"
                    }
                    .to_owned(),
                    spawn_allowed: true,
                },
            )
            .await
            .expect("fixture session");
    }
    store
        .create_mission(
            NewMission {
                id: MISSION.to_owned(),
                root_session_id: ROOT.to_owned(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "fixture incident replay".to_owned(),
                constraints: Vec::new(),
                capability_profile: json!({"version": 1, "grants": []}),
                budget: json!({"maxAutoExtensions": 2}),
                created: 1_700_000_000_000,
            },
            NewMissionEvent {
                id: "evt_fixture_mission_created".to_owned(),
                kind: "mission.created".to_owned(),
                created: 1_700_000_000_000,
                session_id: Some(ROOT.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data: json!({
                    "missionID": MISSION,
                    "rootSessionID": ROOT,
                    "status": "active",
                    "objective": "fixture incident replay",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {"maxAutoExtensions": 2}
                }),
            },
        )
        .await
        .expect("fixture mission");
    for record in records {
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        let session = record["sessionID"].as_str().unwrap_or(ROOT).to_owned();
        let created = record["created"].as_i64().unwrap_or(0);
        match record["record"].as_str().unwrap_or_default() {
            "message" => {
                store
                    .append_message(NewMessage {
                        id,
                        session_id: session,
                        kind: record["kind"].as_str().unwrap_or("assistant").to_owned(),
                        data: record["data"].clone(),
                        time_created: created,
                    })
                    .await
                    .expect("fixture message");
            }
            "policy_denial" => {
                let data = json!({
                    "sessionID": record["sessionID"],
                    "tool": record["tool"],
                    "action": record["action"],
                    "resource": record["resource"],
                    "reasonCode": record["reasonCode"],
                    "source": record["source"],
                    "message": record["message"],
                    "alternative": record["alternative"],
                });
                store
                    .append_event(NewEvent {
                        id,
                        aggregate_id: session,
                        kind: "policy.denied".to_owned(),
                        data,
                        durable: true,
                        version: 1,
                        created,
                    })
                    .await
                    .expect("fixture policy event");
            }
            "verify_nudge" => {
                let data = json!({
                    "sessionID": record["sessionID"],
                    "repoRoot": record["repoRoot"],
                    "snapshotHash": record["snapshotHash"],
                    "blockerKey": record["blockerKey"],
                    "count": record["count"],
                });
                store
                    .append_event(NewEvent {
                        id,
                        aggregate_id: session,
                        kind: "verification.nudge".to_owned(),
                        data,
                        durable: true,
                        version: 1,
                        created,
                    })
                    .await
                    .expect("fixture nudge event");
            }
            "verification_recorded" => {
                let data = json!({
                    "sessionID": record["sessionID"],
                    "id": record["verificationID"],
                    "repoRoot": record["repoRoot"],
                    "snapshotHash": record["snapshotHash"],
                    "scope": record["scope"],
                    "command": record["command"],
                    "source": record["source"],
                    "status": record["status"],
                    "exitCode": record["exitCode"],
                    "durationMs": record["durationMs"],
                });
                store
                    .append_event(NewEvent {
                        id,
                        aggregate_id: session,
                        kind: "verification.recorded".to_owned(),
                        data,
                        durable: true,
                        version: 1,
                        created,
                    })
                    .await
                    .expect("fixture verification event");
            }
            "observer_repair" => {
                store
                    .record_repair(NewRepair {
                        id,
                        root_id: record["rootID"].as_str().unwrap_or(ROOT).to_owned(),
                        target_id: record["targetID"].as_str().unwrap_or_default().to_owned(),
                        kind: record["kind"].as_str().unwrap_or_default().to_owned(),
                        reason: record["reason"].as_str().unwrap_or_default().to_owned(),
                        args_hash: record["argsHash"].as_str().unwrap_or_default().to_owned(),
                        attempt: u32::try_from(record["attempt"].as_u64().unwrap_or(1))
                            .unwrap_or(1),
                        time_created: created,
                    })
                    .await
                    .expect("fixture repair");
            }
            "wait_registered" | "wait_detached" | "background_request" => {
                let wait_id = record["waitID"].as_str().unwrap_or_default();
                let (kind, data) = match record["record"].as_str().unwrap_or_default() {
                    "wait_registered" => (
                        "wait.registered",
                        json!({
                            "sessionID": record["sessionID"],
                            "wait": {
                                "id": wait_id,
                                "toolCallID": record["toolCallID"],
                                "kind": "shell"
                            }
                        }),
                    ),
                    "wait_detached" => (
                        "wait.detached",
                        json!({
                            "sessionID": record["sessionID"],
                            "wait": {"id": wait_id, "kind": "shell"}
                        }),
                    ),
                    _ => (
                        "wait.background_requested",
                        json!({
                            "sessionID": record["sessionID"],
                            "detachedWaitIDs": record["detachedWaitIDs"],
                            "noop": record["noop"]
                        }),
                    ),
                };
                store
                    .append_mission_event(
                        MISSION,
                        NewMissionEvent {
                            id,
                            kind: kind.to_owned(),
                            created,
                            session_id: Some(session),
                            actor_session_id: None,
                            repo_root: None,
                            snapshot_hash: None,
                            data,
                        },
                    )
                    .await
                    .expect("fixture mission event");
            }
            _ => {}
        }
    }
    store
}

pub(crate) async fn replay_once(records: &[Value], base: &Path) -> (Value, FoldMetrics) {
    let work = base.join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let store = seed_store(records, &work).await;
    let options = SessionAuditOptions {
        scope: AuditScope::Tree,
        since: None,
        thresholds: Default::default(),
        generated: Some(1_700_000_999_000),
    };
    let report = build_session_audit_report(&store, &path(&work), ROOT, &options, &HighProbe)
        .await
        .expect("audit report");
    let value = serde_json::to_value(&report).expect("report json");
    let fold = fold_records(records);
    (value, fold)
}

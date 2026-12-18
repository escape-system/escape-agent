use escape_store::{NewMission, NewMissionEvent, NewRepair, PolicyDeniedRow, Store};
use serde_json::json;

use super::audit_verify_usage::create_tree;

fn denial(
    id: &str,
    session: &str,
    reason: &str,
    tool: Option<&str>,
    created: i64,
) -> PolicyDeniedRow {
    PolicyDeniedRow {
        id: id.to_owned(),
        mission_id: Some("mis_audit".to_owned()),
        session_id: session.to_owned(),
        actor_agent: Some("engineer".to_owned()),
        tool_call_id: Some(format!("call_{id}")),
        tool: tool.map(str::to_owned),
        action: "fs.write".to_owned(),
        resource: format!("src/{id}.rs"),
        reason_code: reason.to_owned(),
        alternative_json: Some(
            r#"{"kind":"tool","description":"Use Safe deploy","tool":"job"}"#.to_owned(),
        ),
        source: "manifest_live_path".to_owned(),
        message: format!("denied {id}"),
        created,
    }
}

#[tokio::test]
async fn audit_policy_counts_patterns_recent_since_and_scope() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    for index in 0..25 {
        let session = if index % 3 == 0 {
            "ses_child"
        } else {
            "ses_root"
        };
        let reason = if index % 2 == 0 {
            "live_path_protected"
        } else {
            "complex_side_effect_denied"
        };
        let tool = if index % 5 == 0 { None } else { Some("write") };
        store
            .insert_policy_denied(denial(
                &format!("evt_p{index:02}"),
                session,
                reason,
                tool,
                1_000 + i64::from(index) * 10,
            ))
            .await
            .expect("denial");
    }
    store
        .insert_policy_denied(denial(
            "evt_other",
            "ses_other",
            "live_path_protected",
            Some("write"),
            9_000,
        ))
        .await
        .expect("other denial");

    let tree_ids = vec!["ses_root".to_owned(), "ses_child".to_owned()];
    let data = store.audit_policy(&tree_ids, None).await.expect("policy");
    assert_eq!(data.policy.denials, 25);
    assert_eq!(data.policy.by_reason.get("live_path_protected"), Some(&13));
    assert_eq!(
        data.policy.by_reason.get("complex_side_effect_denied"),
        Some(&12)
    );
    assert_eq!(data.policy.recent.len(), 20);
    assert_eq!(data.policy.recent[0].created, 1_240);
    assert_eq!(data.policy.recent[0].reason_code, "live_path_protected");
    assert_eq!(data.policy.recent[0].tool.as_deref(), Some("write"));
    assert_eq!(
        data.policy.recent[0]
            .alternative
            .as_ref()
            .and_then(|alt| alt.tool.as_deref()),
        Some("job")
    );
    assert!(
        data.policy
            .recent
            .windows(2)
            .all(|pair| pair[0].created >= pair[1].created)
    );
    let live_write = data
        .patterns
        .iter()
        .find(|p| p.reason_code == "live_path_protected" && p.tool.as_deref() == Some("write"))
        .expect("live/write pattern");
    assert_eq!(live_write.count, 10);
    let live_none = data
        .patterns
        .iter()
        .find(|p| p.reason_code == "live_path_protected" && p.tool.is_none())
        .expect("live/none pattern");
    assert_eq!(live_none.count, 3);

    let since = store
        .audit_policy(&tree_ids, Some(1_200))
        .await
        .expect("since");
    assert_eq!(since.policy.denials, 5);
    assert_eq!(since.policy.recent.len(), 5);

    let session = store
        .audit_policy(&["ses_child".to_owned()], None)
        .await
        .expect("session");
    assert_eq!(session.policy.denials, 9);
    assert!(
        session
            .policy
            .recent
            .iter()
            .all(|row| row.resource.contains("src/evt_p"))
    );
}

async fn seed_mission(store: &Store, id: &str, root: &str) {
    store
        .create_mission(
            NewMission {
                id: id.to_owned(),
                root_session_id: root.to_owned(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "audit".to_owned(),
                constraints: Vec::new(),
                capability_profile: json!({"version": 1, "grants": []}),
                budget: json!({}),
                created: 1,
            },
            NewMissionEvent {
                id: format!("evt_created_{id}"),
                kind: "mission.created".to_owned(),
                created: 1,
                session_id: Some(root.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data: json!({
                    "missionID": id,
                    "rootSessionID": root,
                    "status": "active",
                    "objective": "audit",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {}
                }),
            },
        )
        .await
        .expect("mission");
}

async fn wait_event(
    store: &Store,
    mission: &str,
    id: &str,
    kind: &str,
    session: &str,
    created: i64,
    data: serde_json::Value,
) {
    store
        .append_mission_event(
            mission,
            NewMissionEvent {
                id: id.to_owned(),
                kind: kind.to_owned(),
                created,
                session_id: Some(session.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data,
            },
        )
        .await
        .expect("mission event");
}

#[tokio::test]
async fn audit_background_counts_noop_detached_and_foreground_waits() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    seed_mission(&store, "mis_root", "ses_root").await;
    seed_mission(&store, "mis_other", "ses_other").await;
    for (id, kind, session, created, data) in [
        (
            "evt_w1",
            "wait.registered",
            "ses_root",
            100,
            json!({"sessionID":"ses_root","wait":{"id":"wait_1"}}),
        ),
        (
            "evt_w2",
            "wait.registered",
            "ses_child",
            110,
            json!({"sessionID":"ses_child","wait":{"id":"wait_2"}}),
        ),
        (
            "evt_w3",
            "wait.registered",
            "ses_root",
            120,
            json!({"sessionID":"ses_root","wait":{"id":"wait_3"}}),
        ),
        (
            "evt_d1",
            "wait.detached",
            "ses_root",
            130,
            json!({"sessionID":"ses_root","wait":{"id":"wait_1"}}),
        ),
        (
            "evt_b1",
            "wait.background_requested",
            "ses_root",
            140,
            json!({"sessionID":"ses_root","detachedWaitIDs":["wait_1"],"noop":false}),
        ),
        (
            "evt_b2",
            "wait.background_requested",
            "ses_child",
            150,
            json!({"sessionID":"ses_child","detachedWaitIDs":[],"noop":true}),
        ),
        (
            "evt_s1",
            "wait.settled",
            "ses_root",
            160,
            json!({"sessionID":"ses_root","wait":{"id":"wait_1"}}),
        ),
    ] {
        wait_event(&store, "mis_root", id, kind, session, created, data).await;
    }
    wait_event(
        &store,
        "mis_other",
        "evt_other_bg",
        "wait.background_requested",
        "ses_other",
        170,
        json!({"sessionID":"ses_other","detachedWaitIDs":[],"noop":true}),
    )
    .await;

    let tree = store
        .audit_background(&["ses_root".to_owned(), "ses_child".to_owned()], None)
        .await
        .expect("background");
    assert_eq!(tree.requests, 2);
    assert_eq!(tree.noop_requests, 1);
    assert_eq!(tree.detached_waits, 1);
    assert_eq!(tree.foreground_waits, 2);
    let since = store
        .audit_background(&["ses_root".to_owned(), "ses_child".to_owned()], Some(145))
        .await
        .expect("since");
    assert_eq!(since.requests, 1);
    assert_eq!(since.noop_requests, 1);
    assert_eq!(since.detached_waits, 0);
    assert_eq!(since.foreground_waits, 0);
    let root_only = store
        .audit_background(&["ses_root".to_owned()], None)
        .await
        .expect("session");
    assert_eq!(root_only.requests, 1);
    assert_eq!(root_only.noop_requests, 0);
    assert_eq!(root_only.detached_waits, 1);
    assert_eq!(root_only.foreground_waits, 1);
}

#[tokio::test]
async fn audit_observer_maps_repairs_cancellations_and_checkpoints() {
    let store = Store::open_memory().await.expect("store");
    create_tree(&store).await;
    let kinds = [
        "notify",
        "steer",
        "retry_tool",
        "checkpoint",
        "cancel_tool",
        "restart_subagent",
        "interrupt",
        "compact_context",
        "switch_model",
        "repost",
        "unknown",
    ];
    for (index, kind) in kinds.iter().enumerate() {
        store
            .record_repair(NewRepair {
                id: format!("rep_{index}"),
                root_id: "ses_root".to_owned(),
                target_id: if index == 0 {
                    "ses_child".to_owned()
                } else {
                    "call_1".to_owned()
                },
                kind: (*kind).to_owned(),
                reason: "audit".to_owned(),
                args_hash: "h".to_owned(),
                attempt: 1,
                time_created: 100 + i64::try_from(index).unwrap_or(0),
            })
            .await
            .expect("repair");
    }
    for (id, session, mission, created) in [
        ("chk_1", "ses_root", "mis_1", 100),
        ("chk_2", "ses_child", "mis_2", 200),
        ("chk_3", "ses_other", "mis_3", 300),
    ] {
        store
            .insert_checkpoint(escape_store::StoredCheckpoint {
                id: id.to_owned(),
                mission_id: mission.to_owned(),
                session_id: session.to_owned(),
                trigger: "turn.settle".to_owned(),
                step: None,
                state: json!({}),
                created,
            })
            .await
            .expect("checkpoint");
    }
    let tree = store
        .audit_observer(&["ses_root".to_owned(), "ses_child".to_owned()], None)
        .await
        .expect("observer");
    assert_eq!(tree.repairs.notify, 1);
    assert_eq!(tree.repairs.steer, 1);
    assert_eq!(tree.repairs.requeue, 1);
    assert_eq!(tree.repairs.checkpoint, 1);
    assert_eq!(tree.repairs.cancel_tool, 1);
    assert_eq!(tree.repairs.restart_subagent, 1);
    assert_eq!(tree.repairs.interrupt, 1);
    assert_eq!(tree.cancellations, 4);
    assert_eq!(tree.checkpoints, 2);
    let since = store
        .audit_observer(&["ses_root".to_owned(), "ses_child".to_owned()], Some(200))
        .await
        .expect("since");
    assert_eq!(since.checkpoints, 1);
    assert_eq!(since.cancellations, 0);
    let child = store
        .audit_observer(&["ses_child".to_owned()], None)
        .await
        .expect("child");
    assert_eq!(
        child.repairs.notify, 1,
        "repairs targeting the session are included"
    );
    assert_eq!(child.checkpoints, 1);
}

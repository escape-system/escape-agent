use escape_store::{Store, StoreError};
use serde_json::json;

use super::mission_support::{append_durable, mission_event, new_mission, seed_mission};
use super::seed_session;

#[tokio::test]
async fn mutation_checkpoint_policy_and_nudge_mirror_with_mission_resolution() {
    let store = Store::open_memory().await.expect("memory store");
    seed_session(&store, "ses_root").await;
    seed_mission(&store, "mis_1", "ses_root", 1_000).await;
    store
        .create_mission(
            new_mission("mis_alt", "ses_root", "paused", 1_200),
            mission_event(
                "evt_alt_created",
                "mission.created",
                1_200,
                json!({
                    "missionID": "mis_alt",
                    "rootSessionID": "ses_root",
                    "status": "paused",
                    "objective": "alt",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {}
                }),
            ),
        )
        .await
        .expect("paused alternate mission");

    let mutation = json!({
        "sessionID": "ses_root",
        "actorSessionID": "ses_actor",
        "toolCallID": "call_1",
        "tool": "write",
        "action": "fs.write",
        "repoRoot": "/repo/a",
        "snapshotHash": "sha:1",
        "files": ["src/a.rs"]
    });
    append_durable(
        &store,
        "evt_m1",
        "ses_root",
        "mutation.recorded",
        mutation.clone(),
        2_000,
    )
    .await;
    let mutations = store.list_mutations("/repo/a", 0).await.expect("mutations");
    assert_eq!(mutations.len(), 1);
    assert_eq!(mutations[0].event_id, "evt_m1");
    assert_eq!(mutations[0].mission_id, "mis_1");
    assert_eq!(mutations[0].actor_session_id, "ses_actor");
    assert_eq!(mutations[0].tool_call_id, "call_1");
    assert_eq!(mutations[0].files, vec!["src/a.rs".to_owned()]);
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].seq, 2);
    assert_eq!(events[1].id, "evt_m1");
    assert_eq!(events[1].kind, "mutation.recorded");
    assert_eq!(events[1].session_id.as_deref(), Some("ses_root"));
    assert_eq!(events[1].actor_session_id.as_deref(), Some("ses_actor"));
    assert_eq!(events[1].repo_root.as_deref(), Some("/repo/a"));
    assert_eq!(events[1].snapshot_hash.as_deref(), Some("sha:1"));
    assert_eq!(events[1].data, mutation);

    let mutation_alt = json!({
        "sessionID": "ses_root",
        "missionID": "mis_alt",
        "tool": "edit",
        "action": "fs.write",
        "repoRoot": "/repo/a",
        "snapshotHash": "sha:2",
        "files": ["src/b.rs"]
    });
    append_durable(
        &store,
        "evt_m2",
        "ses_root",
        "mutation.recorded",
        mutation_alt.clone(),
        2_100,
    )
    .await;
    let alt_mutations = store.list_mutations("/repo/a", 0).await.expect("mutations");
    let evt_m2 = alt_mutations
        .iter()
        .find(|row| row.event_id == "evt_m2")
        .expect("evt_m2");
    assert_eq!(evt_m2.mission_id, "mis_alt");
    let alt_events = store
        .mission_events("mis_alt", 0, 0)
        .await
        .expect("alt events");
    assert_eq!(
        alt_events.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(alt_events[1].id, "evt_m2");
    assert_eq!(alt_events[1].data, mutation_alt);

    let checkpoint = json!({
        "sessionID": "ses_root",
        "checkpointID": "chk_1",
        "trigger": "turn.settle",
        "step": 3,
        "state": {"schemaVersion": 1, "lastCommittedStep": 3}
    });
    append_durable(
        &store,
        "evt_c1",
        "ses_root",
        "checkpoint.created",
        checkpoint.clone(),
        2_200,
    )
    .await;
    let latest = store
        .latest_checkpoint("mis_1")
        .await
        .expect("latest")
        .expect("checkpoint");
    assert_eq!(latest.id, "chk_1");
    assert_eq!(latest.mission_id, "mis_1");
    assert_eq!(latest.session_id, "ses_root");
    assert_eq!(latest.trigger, "turn.settle");
    assert_eq!(latest.step, Some(3));
    assert!(
        store
            .latest_checkpoint("ses_root")
            .await
            .expect("session fallback absent")
            .is_none()
    );
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 3);
    assert_eq!(events[2].seq, 3);
    assert_eq!(events[2].kind, "checkpoint.created");
    assert_eq!(events[2].data, checkpoint);

    append_durable(
        &store,
        "evt_c2",
        "ses_root",
        "checkpoint.created",
        json!({
            "sessionID": "ses_root",
            "missionID": "mis_alt",
            "checkpointID": "chk_2",
            "trigger": "compaction",
            "state": {}
        }),
        2_300,
    )
    .await;
    let alt_checkpoint = store
        .latest_checkpoint("mis_alt")
        .await
        .expect("alt latest")
        .expect("alt checkpoint");
    assert_eq!(alt_checkpoint.id, "chk_2");
    assert_eq!(alt_checkpoint.mission_id, "mis_alt");
    let alt_events = store
        .mission_events("mis_alt", 0, 0)
        .await
        .expect("alt events");
    assert_eq!(alt_events.len(), 3);
    assert_eq!(alt_events[2].kind, "checkpoint.created");

    let denial = json!({
        "sessionID": "ses_root",
        "assistantMessageID": "msg_1",
        "toolCallID": "call_9",
        "tool": "write",
        "action": "fs.write",
        "resource": "src/lib.rs",
        "reasonCode": "complex_side_effect_denied",
        "alternative": {
            "kind": "delegate",
            "description": "Delegate the edit.",
            "agent": "organizer"
        },
        "message": "Direct edits restricted.",
        "source": "complex"
    });
    append_durable(
        &store,
        "evt_p1",
        "ses_root",
        "policy.denied",
        denial.clone(),
        2_400,
    )
    .await;
    let denials = store
        .list_policy_denied(Some("ses_root"), None, 0)
        .await
        .expect("policy denials");
    assert_eq!(denials.len(), 1);
    let row = &denials[0];
    assert_eq!(row.id, "evt_p1");
    assert_eq!(row.mission_id.as_deref(), Some("mis_1"));
    assert_eq!(row.session_id, "ses_root");
    assert_eq!(row.actor_agent, None);
    assert_eq!(row.tool_call_id.as_deref(), Some("call_9"));
    assert_eq!(row.tool.as_deref(), Some("write"));
    assert_eq!(row.action, "fs.write");
    assert_eq!(row.resource, "src/lib.rs");
    assert_eq!(row.reason_code, "complex_side_effect_denied");
    let alternative: serde_json::Value =
        serde_json::from_str(row.alternative_json.as_deref().expect("alternative json"))
            .expect("alternative json decodes");
    assert_eq!(
        alternative,
        json!({
            "kind": "delegate",
            "description": "Delegate the edit.",
            "agent": "organizer"
        })
    );
    assert_eq!(row.source, "complex");
    assert_eq!(row.message, "Direct edits restricted.");
    assert_eq!(row.created, 2_400);
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 4);
    assert_eq!(events[3].seq, 4);
    assert_eq!(events[3].id, "evt_p1");
    assert_eq!(events[3].kind, "policy.denied");
    assert_eq!(events[3].data, denial);

    append_durable(
        &store,
        "evt_p2",
        "ses_root",
        "policy.denied",
        json!({
            "sessionID": "ses_root",
            "missionID": "mis_alt",
            "tool": "read",
            "action": "fs.read",
            "resource": "/secret",
            "reasonCode": "protected_artifact",
            "message": "Blocked",
            "source": "sandbox"
        }),
        2_500,
    )
    .await;
    let alt_denial = store
        .list_policy_denied(Some("ses_root"), Some("mis_alt"), 0)
        .await
        .expect("alt denial");
    assert_eq!(alt_denial.len(), 1);
    assert_eq!(alt_denial[0].mission_id.as_deref(), Some("mis_alt"));
    assert_eq!(alt_denial[0].alternative_json, None);
    let alt_events = store
        .mission_events("mis_alt", 0, 0)
        .await
        .expect("alt events");
    assert_eq!(alt_events.len(), 4);
    assert_eq!(alt_events[3].kind, "policy.denied");

    append_durable(
        &store,
        "evt_p3",
        "ses_no_mission",
        "policy.denied",
        json!({
            "sessionID": "ses_no_mission",
            "tool": "write",
            "action": "fs.write",
            "resource": "x",
            "reasonCode": "user_denied",
            "message": "No mission",
            "source": "permission"
        }),
        2_550,
    )
    .await;
    let orphan = store
        .list_policy_denied(Some("ses_no_mission"), None, 0)
        .await
        .expect("orphan denial");
    assert_eq!(orphan.len(), 1);
    assert_eq!(orphan[0].mission_id, None);
    assert_eq!(orphan[0].id, "evt_p3");

    append_durable(
        &store,
        "evt_n1",
        "ses_root",
        "verification.nudge",
        json!({
            "sessionID": "ses_root",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:1",
            "blockerKey": "failed:tests",
            "count": 1
        }),
        2_700,
    )
    .await;
    assert_eq!(
        store
            .nudge_count("ses_root", "/repo/a", "sha:1", "failed:tests")
            .await
            .expect("nudge count"),
        1
    );
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(
        events.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "mirrored events keep a dense per-mission seq"
    );
    assert_eq!(events[4].id, "evt_n1");
    assert_eq!(events[4].kind, "verification.nudge");
    assert_eq!(events[4].session_id.as_deref(), Some("ses_root"));
    assert_eq!(events[4].repo_root.as_deref(), Some("/repo/a"));
    assert_eq!(events[4].snapshot_hash.as_deref(), Some("sha:1"));
    let window = store.mission_events("mis_1", 2, 2).await.expect("window");
    assert_eq!(
        window.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![3, 4]
    );
}

#[tokio::test]
async fn mirror_ignores_duplicate_event_id_and_append_dedupes() {
    let store = Store::open_memory().await.expect("memory store");
    seed_mission(&store, "mis_1", "ses_root", 1_000).await;
    let seq = store
        .append_mission_event(
            "mis_1",
            mission_event("evt_dup", "custom.ledger", 1_500, json!({"kept": true})),
        )
        .await
        .expect("pre-existing ledger event");
    assert_eq!(seq, 2);

    append_durable(
        &store,
        "evt_dup",
        "ses_root",
        "verification.recorded",
        json!({
            "sessionID": "ses_root",
            "id": "ver_dup",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:1",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "passed"
        }),
        2_000,
    )
    .await;
    let rows = store
        .list_verifications(Some("/repo/a"), None, None, 0)
        .await
        .expect("verification projected");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "ver_dup");
    assert_eq!(rows[0].mission_id.as_deref(), Some("mis_1"));
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 2, "duplicate event id must not mirror twice");
    assert_eq!(events[1].id, "evt_dup");
    assert_eq!(events[1].kind, "custom.ledger");
    assert_eq!(events[1].data, json!({"kept": true}));

    append_durable(
        &store,
        "evt_v2",
        "ses_root",
        "verification.recorded",
        json!({
            "sessionID": "ses_root",
            "id": "ver_2",
            "repoRoot": "/repo/b",
            "snapshotHash": "sha:2",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "passed"
        }),
        2_100,
    )
    .await;
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(
        events.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2, 3],
        "ignored duplicate does not leave a seq gap"
    );
    let duplicate = store
        .append_mission_event(
            "mis_1",
            mission_event("evt_dup", "custom.dup", 2_200, json!({})),
        )
        .await
        .expect_err("append_mission_event rejects duplicates");
    assert!(matches!(duplicate, StoreError::Conflict(_)));
    let after = store
        .append_mission_event(
            "mis_1",
            mission_event("evt_next", "custom.next", 2_300, json!({})),
        )
        .await
        .expect("next seq");
    assert_eq!(after, 4);
    assert_eq!(
        store
            .mission_events("mis_1", 0, 0)
            .await
            .expect("events")
            .len(),
        4
    );
}

use escape_store::{Store, StoreError};
use serde_json::json;
use tempfile::TempDir;

use super::mission_support::{
    append_durable, mission_created_payload, mission_event, seed_mission,
};
use super::seed_session;

#[tokio::test]
async fn mission_events_dense_seq_projections_and_errors() {
    let store = Store::open_memory().await.expect("memory store");
    seed_mission(&store, "mis_1", "ses_root", 1_000).await;

    let seq = store
        .append_mission_event(
            "mis_1",
            mission_event(
                "evt_status",
                "mission.status.changed",
                2_000,
                json!({"missionID": "mis_1", "from": "active", "to": "paused", "reason": "wait"}),
            ),
        )
        .await
        .expect("status event");
    assert_eq!(seq, 2);
    let row = store.get_mission("mis_1").await.expect("get").expect("row");
    assert_eq!(row.status, "paused");
    assert_eq!(row.version, 2);
    assert_eq!(row.updated, 2_000);

    assert_eq!(
        store
            .append_mission_event(
                "mis_1",
                mission_event(
                    "evt_goal",
                    "mission.goal.updated",
                    2_100,
                    json!({"missionID": "mis_1", "objective": "goal v2"}),
                ),
            )
            .await
            .expect("goal event"),
        3
    );
    assert_eq!(
        store
            .append_mission_event(
                "mis_1",
                mission_event(
                    "evt_constraints",
                    "mission.constraints.updated",
                    2_200,
                    json!({"missionID": "mis_1", "constraints": ["a", "b"]}),
                ),
            )
            .await
            .expect("constraints event"),
        4
    );
    assert_eq!(
        store
            .append_mission_event(
                "mis_1",
                mission_event(
                    "evt_capability",
                    "mission.capability.updated",
                    2_300,
                    json!({
                        "missionID": "mis_1",
                        "capabilityProfile": {
                            "version": 2,
                            "grants": [],
                            "protectedPaths": [".env"]
                        }
                    }),
                ),
            )
            .await
            .expect("capability event"),
        5
    );
    assert_eq!(
        store
            .append_mission_event(
                "mis_1",
                mission_event(
                    "evt_budget",
                    "mission.budget.updated",
                    2_400,
                    json!({"missionID": "mis_1", "budget": {"maxSteps": 99}}),
                ),
            )
            .await
            .expect("budget event"),
        6
    );
    let row = store.get_mission("mis_1").await.expect("get").expect("row");
    assert_eq!(row.objective, "goal v2");
    assert_eq!(row.constraints, vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(
        row.capability_profile,
        json!({"version": 2, "grants": [], "protectedPaths": [".env"]})
    );
    assert_eq!(row.budget, json!({"maxSteps": 99}));
    assert_eq!(row.version, 6);
    assert_eq!(row.updated, 2_400);

    let delegated_seq = store
        .append_mission_event(
            "mis_1",
            mission_event(
                "evt_delegated",
                "mission.capability.delegated",
                2_500,
                json!({
                    "missionID": "mis_1",
                    "sessionID": "ses_child",
                    "grants": [{"action": "verify"}]
                }),
            ),
        )
        .await
        .expect("delegated event");
    assert_eq!(delegated_seq, 7);
    let unchanged = store.get_mission("mis_1").await.expect("get").expect("row");
    assert_eq!(
        unchanged.version, 6,
        "delegation is ledger-only and does not bump mission state"
    );
    assert_eq!(unchanged.updated, 2_400);

    assert_eq!(
        store
            .append_mission_event(
                "mis_1",
                mission_event("evt_unknown", "custom.event", 2_600, json!({"x": 1})),
            )
            .await
            .expect("unknown kind persists"),
        8
    );
    let duplicate_event = store
        .append_mission_event(
            "mis_1",
            mission_event("evt_created_mis_1", "custom.dup", 2_650, json!({})),
        )
        .await
        .expect_err("duplicate event id");
    assert!(
        matches!(
            &duplicate_event,
            StoreError::Conflict(message) if message == "mission event evt_created_mis_1 already exists"
        ),
        "{duplicate_event:?}"
    );

    let bad = store
        .append_mission_event(
            "mis_1",
            mission_event(
                "evt_bad_status",
                "mission.status.changed",
                2_700,
                json!({"missionID": "mis_1", "to": "bogus"}),
            ),
        )
        .await
        .expect_err("invalid status in projection");
    assert!(matches!(bad, StoreError::Invalid(_)));
    let after_bad = store.get_mission("mis_1").await.expect("get").expect("row");
    assert_eq!(after_bad.status, "paused", "failed projection rolls back");
    assert_eq!(after_bad.version, 6);
    assert_eq!(
        store
            .append_mission_event(
                "mis_1",
                mission_event("evt_after_bad", "custom.event", 2_800, json!({})),
            )
            .await
            .expect("dense seq after rollback"),
        9
    );

    let all = store
        .mission_events("mis_1", 0, 0)
        .await
        .expect("all events");
    assert_eq!(
        all.iter().map(|event| event.seq).collect::<Vec<_>>(),
        (1..=9).collect::<Vec<_>>()
    );
    assert_eq!(all[1].kind, "mission.status.changed");
    assert_eq!(all[7].kind, "custom.event");
    assert_eq!(all[7].data, json!({"x": 1}));
    let after_one = store
        .mission_events("mis_1", 1, 2)
        .await
        .expect("after one");
    assert_eq!(
        after_one.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![2, 3]
    );
    assert!(
        store
            .mission_events("mis_missing", 0, 0)
            .await
            .expect("missing")
            .is_empty()
    );

    let upsert = store
        .append_mission_event(
            "mis_upsert",
            mission_event(
                "evt_upsert_created",
                "mission.created",
                5_000,
                mission_created_payload("mis_upsert", "ses_upsert"),
            ),
        )
        .await
        .expect("mission.created upsert");
    assert_eq!(upsert, 1);
    let upserted = store
        .get_mission("mis_upsert")
        .await
        .expect("get upserted")
        .expect("mission upserted row");
    assert_eq!(upserted.root_session_id, "ses_upsert");
    assert_eq!(upserted.status, "active");
    assert_eq!(upserted.version, 1);
    assert_eq!(upserted.created, 5_000);
    assert_eq!(upserted.updated, 5_000);
    assert_eq!(
        store
            .active_mission("ses_upsert")
            .await
            .expect("active")
            .map(|row| row.id),
        Some("mis_upsert".to_owned())
    );
}

#[tokio::test]
async fn mission_ledger_survives_reopen() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("mission.sqlite");
    {
        let store = Store::open(&path).await.expect("open store");
        seed_session(&store, "ses_persist").await;
        seed_mission(&store, "mis_persist", "ses_persist", 1_000).await;
        store
            .append_mission_event(
                "mis_persist",
                mission_event(
                    "evt_persist_goal",
                    "mission.goal.updated",
                    1_500,
                    json!({"missionID": "mis_persist", "objective": "persisted goal"}),
                ),
            )
            .await
            .expect("append goal");
        append_durable(
            &store,
            "evt_persist_ver",
            "ses_persist",
            "verification.recorded",
            json!({
                "sessionID": "ses_persist",
                "id": "ver_persist",
                "repoRoot": "/repo/p",
                "snapshotHash": "sha:p",
                "scope": "root",
                "command": "cargo test",
                "source": "recipe",
                "status": "passed"
            }),
            1_600,
        )
        .await;
        assert!(
            store
                .claim_delivery(
                    "resume:mis_persist:chk_1",
                    "mis_persist",
                    "in",
                    Some("ses_persist"),
                    "chk_1",
                    1_700
                )
                .await
                .expect("claim")
        );
    }
    let store = Store::open(&path).await.expect("reopen store");
    let mission = store
        .get_mission("mis_persist")
        .await
        .expect("get")
        .expect("mission");
    assert_eq!(mission.objective, "persisted goal");
    assert_eq!(mission.version, 2);
    let events = store
        .mission_events("mis_persist", 0, 0)
        .await
        .expect("events");
    assert_eq!(
        events.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(events[2].kind, "verification.recorded");
    let verifications = store
        .list_verifications(Some("/repo/p"), None, None, 0)
        .await
        .expect("verifications");
    assert_eq!(verifications.len(), 1);
    assert_eq!(verifications[0].mission_id.as_deref(), Some("mis_persist"));
    let deliveries = store
        .list_deliveries("mis_persist", 0)
        .await
        .expect("deliveries");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].idempotency_key, "resume:mis_persist:chk_1");
}

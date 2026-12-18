use escape_store::{MissionUpdate, NewMission, NewMissionEvent, Store, StoreError};
use serde_json::json;

use super::mission_support::{
    created_event_id, mission_created_payload, mission_event, new_mission,
};

#[tokio::test]
async fn mission_crud_active_uniqueness_and_epochs() {
    let store = Store::open_memory().await.expect("memory store");
    let created = store
        .create_mission(
            new_mission("mis_1", "ses_root", "active", 1_000),
            NewMissionEvent {
                session_id: Some("ses_root".to_owned()),
                ..mission_event(
                    &created_event_id("mis_1"),
                    "mission.created",
                    1_000,
                    mission_created_payload("mis_1", "ses_root"),
                )
            },
        )
        .await
        .expect("create mission");
    assert_eq!(created.id, "mis_1");
    assert_eq!(created.root_session_id, "ses_root");
    assert_eq!(created.parent_mission_id, None);
    assert_eq!(created.status, "active");
    assert_eq!(created.objective, "objective for mis_1");
    assert_eq!(created.constraints, vec!["no unsafe".to_owned()]);
    assert_eq!(
        created.capability_profile,
        json!({"version": 1, "grants": [{"action": "fs.read"}]})
    );
    assert_eq!(created.budget, json!({"maxSteps": 40}));
    assert_eq!(created.inbox_watermark, None);
    assert_eq!(created.outbox_watermark, None);
    assert_eq!(created.created, 1_000);
    assert_eq!(created.updated, 1_000);
    assert_eq!(created.version, 1);

    assert_eq!(
        store.get_mission("mis_1").await.expect("get"),
        Some(created.clone())
    );
    assert_eq!(
        store.get_mission("mis_missing").await.expect("get missing"),
        None
    );
    assert_eq!(
        store
            .active_mission("ses_root")
            .await
            .expect("active")
            .map(|row| row.id),
        Some("mis_1".to_owned())
    );
    assert_eq!(
        store
            .latest_mission("ses_root")
            .await
            .expect("latest")
            .map(|row| row.id),
        Some("mis_1".to_owned())
    );
    assert!(
        store
            .active_mission("ses_other")
            .await
            .expect("active other")
            .is_none()
    );

    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, created_event_id("mis_1"));
    assert_eq!(events[0].mission_id, "mis_1");
    assert_eq!(events[0].seq, 1);
    assert_eq!(events[0].kind, "mission.created");
    assert_eq!(events[0].session_id.as_deref(), Some("ses_root"));
    assert_eq!(events[0].created, 1_000);

    let duplicate_id = store
        .create_mission(
            new_mission("mis_1", "ses_other", "paused", 1_100),
            mission_event(
                "evt_dup_id",
                "mission.created",
                1_100,
                mission_created_payload("mis_1", "ses_other"),
            ),
        )
        .await
        .expect_err("duplicate mission id");
    assert!(
        matches!(duplicate_id, StoreError::Conflict(_)),
        "{duplicate_id:?}"
    );

    let duplicate_active = store
        .create_mission(
            new_mission("mis_2", "ses_root", "active", 1_200),
            mission_event(
                "evt_mis_2",
                "mission.created",
                1_200,
                mission_created_payload("mis_2", "ses_root"),
            ),
        )
        .await
        .expect_err("second active mission");
    assert!(matches!(duplicate_active, StoreError::Conflict(_)));
    assert_eq!(store.get_mission("mis_2").await.expect("get"), None);

    let bad_status = store
        .create_mission(
            new_mission("mis_bad", "ses_bad", "bogus", 1_250),
            mission_event("evt_bad", "mission.created", 1_250, json!({})),
        )
        .await
        .expect_err("invalid status");
    assert!(matches!(bad_status, StoreError::Invalid(_)));
    let empty_id = store
        .create_mission(
            new_mission("  ", "ses_bad", "active", 1_250),
            mission_event("evt_empty", "mission.created", 1_250, json!({})),
        )
        .await
        .expect_err("empty id");
    assert!(matches!(empty_id, StoreError::Invalid(_)));

    let paused = store
        .create_mission(
            new_mission("mis_paused", "ses_root", "paused", 1_300),
            mission_event(
                "evt_paused",
                "mission.created",
                1_300,
                mission_created_payload("mis_paused", "ses_root"),
            ),
        )
        .await
        .expect("paused mission");
    assert_eq!(paused.status, "paused");
    assert_eq!(
        store
            .active_mission("ses_root")
            .await
            .expect("active")
            .map(|row| row.id),
        Some("mis_1".to_owned())
    );
    assert_eq!(
        store
            .latest_mission("ses_root")
            .await
            .expect("latest")
            .map(|row| row.id),
        Some("mis_paused".to_owned())
    );

    let updated = store
        .update_mission(
            "mis_1",
            MissionUpdate {
                status: Some("paused".to_owned()),
                objective: Some("new objective".to_owned()),
                constraints: Some(vec!["c1".to_owned(), "c2".to_owned()]),
                capability_profile: Some(json!({"version": 2, "grants": []})),
                budget: Some(json!({"maxSteps": 60})),
                inbox_watermark: Some("msg_1".to_owned()),
                outbox_watermark: None,
                updated: 2_000,
            },
        )
        .await
        .expect("update mission");
    assert_eq!(updated.status, "paused");
    assert_eq!(updated.objective, "new objective");
    assert_eq!(updated.constraints, vec!["c1".to_owned(), "c2".to_owned()]);
    assert_eq!(
        updated.capability_profile,
        json!({"version": 2, "grants": []})
    );
    assert_eq!(updated.budget, json!({"maxSteps": 60}));
    assert_eq!(updated.inbox_watermark.as_deref(), Some("msg_1"));
    assert_eq!(updated.outbox_watermark, None);
    assert_eq!(updated.created, 1_000);
    assert_eq!(updated.updated, 2_000);
    assert_eq!(updated.version, 2);
    assert!(
        store
            .active_mission("ses_root")
            .await
            .expect("active")
            .is_none()
    );

    let invalid = store
        .update_mission(
            "mis_1",
            MissionUpdate {
                status: Some("completed".to_owned()),
                updated: 2_100,
                ..MissionUpdate::default()
            },
        )
        .await
        .expect_err("paused cannot complete directly");
    assert!(matches!(invalid, StoreError::Invalid(_)));
    assert_eq!(
        store
            .get_mission("mis_1")
            .await
            .expect("get")
            .expect("row")
            .status,
        "paused",
        "invalid transition must not mutate the row"
    );

    let resumed = store
        .update_mission(
            "mis_1",
            MissionUpdate {
                status: Some("active".to_owned()),
                updated: 2_200,
                ..MissionUpdate::default()
            },
        )
        .await
        .expect("resume");
    assert_eq!(resumed.status, "active");
    assert_eq!(resumed.version, 3);

    let blocked = store
        .update_mission(
            "mis_1",
            MissionUpdate {
                status: Some("blocked".to_owned()),
                updated: 2_300,
                ..MissionUpdate::default()
            },
        )
        .await
        .expect("block");
    assert_eq!(blocked.status, "blocked");
    let failed = store
        .update_mission(
            "mis_1",
            MissionUpdate {
                status: Some("failed".to_owned()),
                updated: 2_400,
                ..MissionUpdate::default()
            },
        )
        .await
        .expect("fail");
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.version, 5);
    for terminal_next in ["active", "paused", "blocked", "completed", "cancelled"] {
        let error = store
            .update_mission(
                "mis_1",
                MissionUpdate {
                    status: Some(terminal_next.to_owned()),
                    updated: 2_500,
                    ..MissionUpdate::default()
                },
            )
            .await
            .expect_err("terminal state is absorbing");
        assert!(matches!(error, StoreError::Invalid(_)));
    }
    let unknown_status = store
        .update_mission(
            "mis_paused",
            MissionUpdate {
                status: Some("weird".to_owned()),
                updated: 2_600,
                ..MissionUpdate::default()
            },
        )
        .await
        .expect_err("invalid status string");
    assert!(matches!(unknown_status, StoreError::Invalid(_)));
    let missing = store
        .update_mission(
            "mis_missing",
            MissionUpdate {
                updated: 2_700,
                ..MissionUpdate::default()
            },
        )
        .await
        .expect_err("missing mission");
    assert!(matches!(missing, StoreError::NotFound(_)));

    let son = store
        .create_mission(
            NewMission {
                parent_mission_id: Some("mis_1".to_owned()),
                ..new_mission("mis_epoch_2", "ses_root", "active", 3_000)
            },
            mission_event(
                "evt_epoch_2",
                "mission.created",
                3_000,
                json!({
                    "missionID": "mis_epoch_2",
                    "rootSessionID": "ses_root",
                    "parentMissionID": "mis_1",
                    "status": "active",
                    "objective": "follow-up",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {}
                }),
            ),
        )
        .await
        .expect("follow-up epoch");
    assert_eq!(son.parent_mission_id.as_deref(), Some("mis_1"));
    assert_eq!(
        store
            .active_mission("ses_root")
            .await
            .expect("active")
            .map(|row| row.id),
        Some("mis_epoch_2".to_owned())
    );
    let prior = store
        .get_mission("mis_1")
        .await
        .expect("get prior")
        .expect("prior row");
    assert_eq!(prior.status, "failed");
    assert_eq!(
        prior.objective, "new objective",
        "prior epoch stays immutable"
    );
}

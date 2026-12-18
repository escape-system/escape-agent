use escape_store::Store;
use serde_json::json;

use super::mission_support::{append_durable, seed_child_session, seed_mission};
use super::seed_session;

#[tokio::test]
async fn verification_queued_started_recorded_project_and_mirror() {
    let store = Store::open_memory().await.expect("memory store");
    seed_mission(&store, "mis_1", "ses_root", 1_000).await;

    let queued = json!({
        "sessionID": "ses_root",
        "id": "ver_1",
        "repoRoot": "/repo/a",
        "snapshotHash": "sha:1",
        "scope": "root",
        "recipeID": "verify-unit",
        "jobID": "job_1"
    });
    append_durable(
        &store,
        "evt_vq",
        "ses_root",
        "verification.queued",
        queued.clone(),
        1_500,
    )
    .await;
    let rows = store
        .list_verifications(Some("/repo/a"), None, None, 0)
        .await
        .expect("verifications");
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.id, "ver_1");
    assert_eq!(row.created, 1_500);
    assert_eq!(row.session_id, "ses_root");
    assert_eq!(row.repo_root, "/repo/a");
    assert_eq!(row.snapshot_hash, "sha:1");
    assert_eq!(row.scope, "root");
    assert_eq!(row.paths, None);
    assert_eq!(row.command, "", "no command yet");
    assert_eq!(row.recipe_id.as_deref(), Some("verify-unit"));
    assert_eq!(row.job_id.as_deref(), Some("job_1"));
    assert_eq!(row.tool_call_id, None);
    assert_eq!(row.source, "recipe");
    assert_eq!(row.status, "queued");
    assert_eq!(row.exit_code, None);
    assert_eq!(row.duration_ms, None);
    assert_eq!(row.failure_signature, None);
    assert_eq!(row.event_id.as_deref(), Some("evt_vq"));
    assert_eq!(row.mission_id.as_deref(), Some("mis_1"));

    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].seq, 2);
    assert_eq!(events[1].id, "evt_vq");
    assert_eq!(events[1].kind, "verification.queued");
    assert_eq!(events[1].session_id.as_deref(), Some("ses_root"));
    assert_eq!(events[1].repo_root.as_deref(), Some("/repo/a"));
    assert_eq!(events[1].snapshot_hash.as_deref(), Some("sha:1"));
    assert_eq!(events[1].data, queued);

    let started = json!({
        "sessionID": "ses_root",
        "id": "ver_1",
        "repoRoot": "/repo/a",
        "snapshotHash": "sha:1",
        "scope": "subtree",
        "paths": ["src"],
        "recipeID": "verify-unit",
        "jobID": "job_1"
    });
    append_durable(
        &store,
        "evt_vs",
        "ses_root",
        "verification.started",
        started.clone(),
        1_600,
    )
    .await;
    let row = store
        .list_verifications(Some("/repo/a"), None, None, 0)
        .await
        .expect("rows")
        .into_iter()
        .next()
        .expect("one row");
    assert_eq!(row.status, "running");
    assert_eq!(row.event_id.as_deref(), Some("evt_vs"));
    assert_eq!(
        row.created, 1_600,
        "created is event.created for the upsert"
    );
    assert_eq!(row.scope, "subtree");
    assert_eq!(row.paths, Some(vec!["src".to_owned()]));
    assert_eq!(row.command, "");
    assert_eq!(row.mission_id.as_deref(), Some("mis_1"));
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 3);
    assert_eq!(events[2].id, "evt_vs");
    assert_eq!(events[2].kind, "verification.started");
    assert_eq!(events[2].data, started);

    let recorded = json!({
        "sessionID": "ses_root",
        "id": "ver_1",
        "repoRoot": "/repo/a",
        "snapshotHash": "sha:1",
        "scope": "subtree",
        "paths": ["src"],
        "command": "cargo test -p demo",
        "recipeID": "verify-unit",
        "jobID": "job_1",
        "source": "recipe",
        "status": "passed",
        "exitCode": 0,
        "durationMs": 1_200
    });
    append_durable(
        &store,
        "evt_vr",
        "ses_root",
        "verification.recorded",
        recorded.clone(),
        2_000,
    )
    .await;
    let row = store
        .list_verifications(Some("/repo/a"), None, None, 0)
        .await
        .expect("rows")
        .into_iter()
        .next()
        .expect("one row");
    assert_eq!(row.status, "passed");
    assert_eq!(row.command, "cargo test -p demo");
    assert_eq!(row.exit_code, Some(0));
    assert_eq!(row.duration_ms, Some(1_200));
    assert_eq!(row.event_id.as_deref(), Some("evt_vr"));
    assert_eq!(row.mission_id.as_deref(), Some("mis_1"));
    let events = store.mission_events("mis_1", 0, 0).await.expect("events");
    assert_eq!(events.len(), 4);
    assert_eq!(events[3].id, "evt_vr");
    assert_eq!(events[3].kind, "verification.recorded");
    assert_eq!(events[3].data, recorded);

    append_durable(
        &store,
        "evt_none_q",
        "ses_no_mission",
        "verification.queued",
        json!({
            "sessionID": "ses_no_mission",
            "id": "ver_none",
            "repoRoot": "/repo/none",
            "snapshotHash": "sha:none",
            "scope": "root"
        }),
        2_100,
    )
    .await;
    let no_mission = store
        .list_verifications(Some("/repo/none"), None, None, 0)
        .await
        .expect("no mission rows");
    assert_eq!(no_mission.len(), 1);
    assert_eq!(no_mission[0].mission_id, None);
    assert_eq!(no_mission[0].status, "queued");
    assert_eq!(no_mission[0].event_id.as_deref(), Some("evt_none_q"));
}

#[tokio::test]
async fn verification_progress_resolves_child_root_and_preserves_command() {
    let store = Store::open_memory().await.expect("memory store");
    seed_session(&store, "ses_root").await;
    seed_child_session(&store, "ses_child", "ses_root").await;
    seed_mission(&store, "mis_root", "ses_root", 1_000).await;

    append_durable(
        &store,
        "evt_child_q",
        "ses_child",
        "verification.queued",
        json!({
            "sessionID": "ses_child",
            "id": "ver_child",
            "repoRoot": "/repo/child",
            "snapshotHash": "sha:child",
            "scope": "root"
        }),
        1_500,
    )
    .await;
    let child_rows = store
        .list_verifications(Some("/repo/child"), None, None, 0)
        .await
        .expect("child rows");
    assert_eq!(child_rows.len(), 1);
    assert_eq!(child_rows[0].mission_id.as_deref(), Some("mis_root"));
    let events = store
        .mission_events("mis_root", 0, 0)
        .await
        .expect("events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].kind, "verification.queued");
    assert_eq!(events[1].session_id.as_deref(), Some("ses_child"));

    append_durable(
        &store,
        "evt_cmd_q",
        "ses_root",
        "verification.queued",
        json!({
            "sessionID": "ses_root",
            "id": "ver_cmd",
            "repoRoot": "/repo/cmd",
            "snapshotHash": "sha:cmd",
            "scope": "root"
        }),
        1_600,
    )
    .await;
    append_durable(
        &store,
        "evt_cmd_r",
        "ses_root",
        "verification.recorded",
        json!({
            "sessionID": "ses_root",
            "id": "ver_cmd",
            "repoRoot": "/repo/cmd",
            "snapshotHash": "sha:cmd",
            "scope": "root",
            "command": "cargo test --workspace",
            "source": "recipe",
            "status": "passed"
        }),
        1_700,
    )
    .await;
    append_durable(
        &store,
        "evt_cmd_q2",
        "ses_root",
        "verification.queued",
        json!({
            "sessionID": "ses_root",
            "id": "ver_cmd",
            "repoRoot": "/repo/cmd",
            "snapshotHash": "sha:cmd",
            "scope": "root"
        }),
        1_800,
    )
    .await;
    let cmd_row = store
        .list_verifications(Some("/repo/cmd"), None, None, 0)
        .await
        .expect("cmd rows")
        .into_iter()
        .next()
        .expect("cmd row");
    assert_eq!(cmd_row.status, "queued");
    assert_eq!(cmd_row.event_id.as_deref(), Some("evt_cmd_q2"));
    assert_eq!(
        cmd_row.command, "cargo test --workspace",
        "progress upserts preserve an existing command"
    );
    assert_eq!(cmd_row.mission_id.as_deref(), Some("mis_root"));

    seed_mission(&store, "mis_other", "ses_other", 1_900).await;
    append_durable(
        &store,
        "evt_override",
        "ses_child",
        "verification.queued",
        json!({
            "sessionID": "ses_child",
            "missionID": "mis_other",
            "id": "ver_override",
            "repoRoot": "/repo/override",
            "snapshotHash": "sha:o",
            "scope": "root"
        }),
        2_000,
    )
    .await;
    let override_row = store
        .list_verifications(Some("/repo/override"), None, None, 0)
        .await
        .expect("override rows")
        .into_iter()
        .next()
        .expect("override row");
    assert_eq!(override_row.mission_id.as_deref(), Some("mis_other"));
    let other_events = store
        .mission_events("mis_other", 0, 0)
        .await
        .expect("other events");
    assert_eq!(other_events.len(), 2);
    assert_eq!(other_events[1].id, "evt_override");
    assert_eq!(other_events[1].mission_id, "mis_other");
}

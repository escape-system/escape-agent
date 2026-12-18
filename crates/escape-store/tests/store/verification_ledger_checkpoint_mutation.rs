use escape_store::{NewEvent, Store, StoreError, StoredCheckpoint};
use serde_json::json;

use super::verification_ledger_support::append_event;

#[tokio::test]
async fn checkpoint_events_project_and_queries() {
    let store = Store::open_memory().await.expect("memory store");
    append_event(
        &store,
        "evt_c1",
        "ses_1",
        "checkpoint.created",
        json!({
            "sessionID": "ses_1",
            "checkpointID": "chk_1",
            "trigger": "turn.settle",
            "state": {"schemaVersion": 1, "lastCommittedStep": 3}
        }),
        1_000,
    )
    .await;
    let latest = store
        .latest_checkpoint("ses_1")
        .await
        .expect("latest")
        .expect("checkpoint");
    assert_eq!(latest.id, "chk_1");
    assert_eq!(latest.mission_id, "ses_1", "session id is the P0 fallback");
    assert_eq!(latest.session_id, "ses_1");
    assert_eq!(latest.trigger, "turn.settle");
    assert_eq!(latest.step, None);
    assert_eq!(
        latest.state,
        json!({"schemaVersion": 1, "lastCommittedStep": 3})
    );
    assert_eq!(latest.created, 1_000);

    append_event(
        &store,
        "evt_c2",
        "ses_1",
        "checkpoint.created",
        json!({
            "sessionID": "ses_1",
            "checkpointID": "chk_2",
            "missionID": "mis_9",
            "trigger": "observer.repair",
            "step": 7,
            "state": {"schemaVersion": 1, "lastError": "silent tool"}
        }),
        2_000,
    )
    .await;
    let mission_latest = store
        .latest_checkpoint("mis_9")
        .await
        .expect("latest mission checkpoint")
        .expect("checkpoint");
    assert_eq!(mission_latest.id, "chk_2");
    assert_eq!(mission_latest.mission_id, "mis_9");
    assert_eq!(mission_latest.step, Some(7));
    assert_eq!(mission_latest.trigger, "observer.repair");

    let session_rows = store
        .checkpoints_for_session("ses_1", 0)
        .await
        .expect("session checkpoints");
    assert_eq!(
        session_rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        vec!["chk_2", "chk_1"]
    );
    let limited = store
        .checkpoints_for_session("ses_1", 1)
        .await
        .expect("limited checkpoints");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, "chk_2");
    assert!(
        store
            .checkpoints_for_session("ses_other", 5)
            .await
            .expect("other session")
            .is_empty()
    );

    store
        .insert_checkpoint(StoredCheckpoint {
            id: "chk_3".to_owned(),
            mission_id: "ses_1".to_owned(),
            session_id: "ses_1".to_owned(),
            trigger: "manual".to_owned(),
            step: Some(2),
            state: json!({"manual": true}),
            created: 1_500,
        })
        .await
        .expect("insert checkpoint");
    let latest_session = store
        .latest_checkpoint("ses_1")
        .await
        .expect("latest session checkpoint")
        .expect("checkpoint");
    assert_eq!(latest_session.id, "chk_3");
    assert_eq!(latest_session.step, Some(2));
    assert_eq!(latest_session.state, json!({"manual": true}));

    let duplicate = store
        .insert_checkpoint(StoredCheckpoint {
            id: "chk_3".to_owned(),
            mission_id: "ses_1".to_owned(),
            session_id: "ses_1".to_owned(),
            trigger: "manual".to_owned(),
            step: None,
            state: json!({}),
            created: 1_600,
        })
        .await
        .expect_err("duplicate checkpoint id");
    assert!(
        matches!(duplicate, StoreError::Conflict(_)),
        "{duplicate:?}"
    );

    let invalid = store
        .insert_checkpoint(StoredCheckpoint {
            id: "chk_4".to_owned(),
            mission_id: "ses_1".to_owned(),
            session_id: "ses_1".to_owned(),
            trigger: "  ".to_owned(),
            step: None,
            state: json!({}),
            created: 1_700,
        })
        .await
        .expect_err("empty trigger");
    assert!(matches!(invalid, StoreError::Invalid(_)), "{invalid:?}");

    // Replaying the same checkpoint id through the event log replaces the row.
    append_event(
        &store,
        "evt_c3",
        "ses_1",
        "checkpoint.created",
        json!({
            "sessionID": "ses_1",
            "checkpointID": "chk_1",
            "trigger": "compaction",
            "state": {"schemaVersion": 1}
        }),
        3_000,
    )
    .await;
    let replaced = store
        .latest_checkpoint("ses_1")
        .await
        .expect("latest replaced")
        .expect("checkpoint");
    assert_eq!(replaced.id, "chk_1");
    assert_eq!(replaced.trigger, "compaction");
    assert_eq!(replaced.created, 3_000);
    assert_eq!(replaced.state, json!({"schemaVersion": 1}));
}

#[tokio::test]
async fn mutation_events_project_and_list_by_repo() {
    let store = Store::open_memory().await.expect("memory store");
    append_event(
        &store,
        "evt_m1",
        "ses_a",
        "mutation.recorded",
        json!({
            "sessionID": "ses_a",
            "tool": "write",
            "action": "fs.write",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:1",
            "files": ["src/a.rs", "src/b.rs"]
        }),
        1_000,
    )
    .await;
    append_event(
        &store,
        "evt_m2",
        "ses_b",
        "mutation.recorded",
        json!({
            "sessionID": "ses_b",
            "actorSessionID": "ses_actor",
            "toolCallID": "call_2",
            "tool": "edit",
            "action": "fs.write",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:2",
            "files": ["src/a.rs"],
            "missionID": "mis_5"
        }),
        2_000,
    )
    .await;
    append_event(
        &store,
        "evt_m3",
        "ses_a",
        "mutation.recorded",
        json!({
            "sessionID": "ses_a",
            "tool": "patch",
            "action": "fs.write",
            "repoRoot": "/repo/a",
            "snapshotHash": "sha:3",
            "files": []
        }),
        3_000,
    )
    .await;
    append_event(
        &store,
        "evt_m4",
        "ses_c",
        "mutation.recorded",
        json!({
            "sessionID": "ses_c",
            "tool": "symbol_edit",
            "action": "fs.write",
            "repoRoot": "/repo/b",
            "snapshotHash": "sha:b",
            "files": ["lib.rs"]
        }),
        4_000,
    )
    .await;

    let repo_a = store
        .list_mutations("/repo/a", 0)
        .await
        .expect("repo a mutations");
    assert_eq!(
        repo_a
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_m3", "evt_m2", "evt_m1"]
    );
    let first = repo_a
        .iter()
        .find(|row| row.event_id == "evt_m1")
        .expect("evt_m1");
    assert_eq!(first.mission_id, "ses_a", "session id is the P0 fallback");
    assert_eq!(first.session_id, "ses_a");
    assert_eq!(
        first.actor_session_id, "ses_a",
        "actor falls back to session"
    );
    assert_eq!(first.tool_call_id, "", "missing tool call id is empty");
    assert_eq!(first.tool, "write");
    assert_eq!(first.action, "fs.write");
    assert_eq!(first.repo_root, "/repo/a");
    assert_eq!(first.snapshot_hash, "sha:1");
    assert_eq!(
        first.files,
        vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()]
    );
    assert_eq!(first.created, 1_000);

    let second = repo_a
        .iter()
        .find(|row| row.event_id == "evt_m2")
        .expect("evt_m2");
    assert_eq!(second.mission_id, "mis_5");
    assert_eq!(second.actor_session_id, "ses_actor");
    assert_eq!(second.tool_call_id, "call_2");

    let empty = repo_a
        .iter()
        .find(|row| row.event_id == "evt_m3")
        .expect("evt_m3");
    assert!(empty.files.is_empty());

    let limited = store
        .list_mutations("/repo/a", 2)
        .await
        .expect("limited mutations");
    assert_eq!(
        limited
            .iter()
            .map(|row| row.event_id.as_str())
            .collect::<Vec<_>>(),
        vec!["evt_m3", "evt_m2"]
    );
    let repo_b = store
        .list_mutations("/repo/b", 0)
        .await
        .expect("repo b mutations");
    assert_eq!(repo_b.len(), 1);
    assert_eq!(repo_b[0].event_id, "evt_m4");
    assert!(
        store
            .list_mutations("/repo/missing", 0)
            .await
            .expect("missing repo")
            .is_empty()
    );
}

#[tokio::test]
async fn event_sequence_stays_dense_and_ephemeral_events_write_nothing() {
    let store = Store::open_memory().await.expect("memory store");
    let seq_verification = append_event(
        &store,
        "evt_seq_1",
        "ses_seq",
        "verification.recorded",
        json!({
            "sessionID": "ses_seq",
            "id": "ver_seq",
            "repoRoot": "/repo",
            "snapshotHash": "sha:1",
            "scope": "root",
            "command": "cargo test",
            "source": "shell",
            "status": "passed"
        }),
        100,
    )
    .await;
    let seq_unknown = append_event(
        &store,
        "evt_seq_2",
        "ses_seq",
        "session.unknown.custom",
        json!({"sessionID": "ses_seq"}),
        200,
    )
    .await;
    let seq_checkpoint = append_event(
        &store,
        "evt_seq_3",
        "ses_seq",
        "checkpoint.created",
        json!({
            "sessionID": "ses_seq",
            "checkpointID": "chk_seq",
            "trigger": "manual",
            "state": {}
        }),
        300,
    )
    .await;
    assert_eq!(
        (seq_verification, seq_unknown, seq_checkpoint),
        (1, 2, 3),
        "new projections must not perturb dense event sequencing"
    );

    let ephemeral = store
        .append_event(NewEvent {
            id: "evt_ephemeral".to_owned(),
            aggregate_id: "ses_seq".to_owned(),
            kind: "session.wait.updated".to_owned(),
            data: json!({"sessionID": "ses_seq"}),
            durable: false,
            version: 1,
            created: 400,
        })
        .await
        .expect("ephemeral append");
    assert_eq!(ephemeral, 0);

    let events = store.events_after("ses_seq", 0, 10).await.expect("events");
    assert_eq!(
        events
            .iter()
            .map(|event| (event.id.as_str(), event.seq, event.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("evt_seq_1", 1, "verification.recorded"),
            ("evt_seq_2", 2, "session.unknown.custom"),
            ("evt_seq_3", 3, "checkpoint.created"),
        ]
    );

    let duplicate = store
        .append_event(NewEvent {
            id: "evt_seq_1".to_owned(),
            aggregate_id: "ses_seq".to_owned(),
            kind: "verification.recorded".to_owned(),
            data: json!({}),
            durable: true,
            version: 1,
            created: 500,
        })
        .await
        .expect_err("duplicate event id");
    assert!(
        matches!(duplicate, StoreError::Conflict(_)),
        "{duplicate:?}"
    );
    let events_after_conflict = store
        .events_after("ses_seq", 0, 10)
        .await
        .expect("events after conflict");
    assert_eq!(events_after_conflict.len(), 3);

    assert_eq!(
        store
            .list_verifications(None, None, None, 0)
            .await
            .expect("verifications")
            .len(),
        1
    );
    assert_eq!(
        store
            .checkpoints_for_session("ses_seq", 0)
            .await
            .expect("checkpoints")
            .len(),
        1
    );
}

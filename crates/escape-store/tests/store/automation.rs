use escape_store::{
    AutomationRow, AutomationSettle, AutomationUpdate, Delivery, NewAutomation, NewInbox,
    NewSchedule, ScheduleAction, ScheduleEnds, ScheduleOutcome, ScheduleWhen, Store,
};
use escape_types::{
    AUTOMATION_MAX_OUTPUT_BYTES, AutomationAction, AutomationEventPosition, AutomationId,
    AutomationOutcome, AutomationRunCause, AutomationRunRecord, AutomationStatus, AutomationTarget,
    AutomationTrigger, MessageId, ProjectId, SessionId, SessionTarget,
};
use serde_json::json;
use tempfile::TempDir;

use super::seed_session;

fn cron_trigger(expr: &str) -> AutomationTrigger {
    AutomationTrigger::Cron {
        cron: expr.to_owned(),
        tz: Some("UTC".to_owned()),
    }
}

fn shell_action(cmd: &str) -> AutomationAction {
    AutomationAction::Shell {
        command: cmd.to_owned(),
    }
}

fn base_new(id: &str, project: &str, dir: &str, name: &str, created: i64) -> NewAutomation {
    NewAutomation {
        id: Some(AutomationId::from_wire(id)),
        project_id: ProjectId::from_wire(project),
        session_id: None,
        directory: dir.to_owned(),
        name: name.to_owned(),
        trigger: cron_trigger("0 9 * * *"),
        tz: "UTC".to_owned(),
        action: shell_action("echo ok"),
        status: AutomationStatus::Active,
        next_due_at: Some(created + 60_000),
        expires_at: None,
        state: None,
        event_position: None,
        time_created: created,
    }
}

#[tokio::test]
async fn fresh_database_applies_0022_automation_and_preserves_on_session_delete() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("fresh_auto.sqlite");
    let store = Store::open(&path).await.expect("open fresh store");
    seed_session(&store, "ses_owner").await;

    let mut new = base_new("aut_persist", "prj_1", "/tmp/one", "nightly", 1_000);
    new.session_id = Some(SessionId::from_wire("ses_owner"));
    store.create_automation(new).await.expect("create");
    store
        .record_automation_run(AutomationRunRecord {
            id: "run_1".to_owned(),
            automation_id: AutomationId::from_wire("aut_persist"),
            cause: AutomationRunCause::Scheduled,
            started_at: 2_000,
            finished_at: Some(2_500),
            duration_ms: Some(500),
            outcome: AutomationOutcome::Fired,
            output: Some("ok".to_owned()),
            session_id: Some(SessionId::from_wire("ses_owner")),
            message_id: None,
            job_id: Some("job_1".to_owned()),
        })
        .await
        .expect("record run");

    store
        .delete_session("ses_owner")
        .await
        .expect("delete session");
    assert!(
        store
            .get_session("ses_owner")
            .await
            .expect("probe session")
            .is_none()
    );

    let row = store
        .get_automation(&AutomationId::from_wire("aut_persist"))
        .await
        .expect("get")
        .expect("automation must survive session delete");
    assert_eq!(row.session_id, Some(SessionId::from_wire("ses_owner")));
    assert_eq!(
        store
            .list_automation_runs(&AutomationId::from_wire("aut_persist"), 0)
            .await
            .expect("runs")
            .len(),
        1
    );

    assert!(
        store
            .delete_automation(&AutomationId::from_wire("aut_persist"))
            .await
            .expect("delete automation")
    );
    drop(store);

    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    let journaled: i64 = connection
        .query_row(
            "SELECT count(*) FROM migration WHERE id = '0022_automation'",
            [],
            |row| row.get(0),
        )
        .expect("migration row");
    assert_eq!(journaled, 1);

    let remaining_runs: i64 = connection
        .query_row(
            "SELECT count(*) FROM automation_run WHERE automation_id = 'aut_persist'",
            [],
            |row| row.get(0),
        )
        .expect("cascade check");
    assert_eq!(remaining_runs, 0, "deleting automation must cascade runs");

    for index in [
        "automation_project_idx",
        "automation_session_idx",
        "automation_active_idx",
        "automation_run_auto_time_idx",
        "session_root_time_idx",
    ] {
        let count: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [index],
                |row| row.get(0),
            )
            .expect("index probe");
        assert_eq!(count, 1, "index {index} must exist");
    }
}

#[tokio::test]
async fn database_at_0021_upgrades_to_0022_migrating_compatible_schedules_idempotently() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("upgrade_auto.sqlite");
    let before_checksums: Vec<(String, String)>;
    let sch_in_id: String;
    let sch_every_id: String;
    let sch_capped_id: String;
    let sch_done_id: String;

    {
        let store = Store::open(&path).await.expect("open store");
        seed_session(&store, "ses_s1").await;
        seed_session(&store, "ses_s2").await;

        let in_info = store
            .create_schedule(NewSchedule {
                session_id: "ses_s1".to_owned(),
                name: Some("oneshot".to_owned()),
                when: ScheduleWhen::In {
                    r#in: "5 minutes".to_owned(),
                    tz: None,
                },
                ends: None,
                action: ScheduleAction::Prompt {
                    prompt: "ping".to_owned(),
                },
                time_created: 1_000_000,
            })
            .await
            .expect("in schedule");
        sch_in_id = in_info["id"].as_str().unwrap().to_owned();

        let every_info = store
            .create_schedule(NewSchedule {
                session_id: "ses_s2".to_owned(),
                name: None,
                when: ScheduleWhen::Every {
                    every: "2 hours".to_owned(),
                    tz: None,
                },
                ends: None,
                action: ScheduleAction::Prompt {
                    prompt: "tick".to_owned(),
                },
                time_created: 2_000_000,
            })
            .await
            .expect("every schedule");
        sch_every_id = every_info["id"].as_str().unwrap().to_owned();

        let capped_info = store
            .create_schedule(NewSchedule {
                session_id: "ses_s2".to_owned(),
                name: Some("capped".to_owned()),
                when: ScheduleWhen::Cron {
                    cron: "0 9 * * *".to_owned(),
                    tz: Some("UTC".to_owned()),
                },
                ends: Some(ScheduleEnds {
                    after: None,
                    at: None,
                    times: Some(3),
                }),
                action: ScheduleAction::Prompt {
                    prompt: "limited".to_owned(),
                },
                time_created: 3_000_000,
            })
            .await
            .expect("capped schedule");
        sch_capped_id = capped_info["id"].as_str().unwrap().to_owned();

        let done_info = store
            .create_schedule(NewSchedule {
                session_id: "ses_s1".to_owned(),
                name: Some("spent".to_owned()),
                when: ScheduleWhen::In {
                    r#in: "1 minute".to_owned(),
                    tz: None,
                },
                ends: Some(ScheduleEnds {
                    after: None,
                    at: None,
                    times: Some(1),
                }),
                action: ScheduleAction::Prompt {
                    prompt: "once".to_owned(),
                },
                time_created: 4_000_000,
            })
            .await
            .expect("done schedule");
        sch_done_id = done_info["id"].as_str().unwrap().to_owned();
        store
            .mark_schedule_fired(&sch_done_id, ScheduleOutcome::Fired, None, 1)
            .await
            .expect("mark done");
    }

    // Roll back 0022 and inject a corrupt legacy row to confirm safe skipping.
    {
        let connection = rusqlite::Connection::open(&path).expect("raw connection");
        before_checksums = checksums_without_0022(&connection);
        assert!(!before_checksums.is_empty());
        connection
            .execute_batch(
                "DROP TABLE IF EXISTS automation_run;
                 DROP TABLE IF EXISTS automation;
                 DROP INDEX IF EXISTS session_root_time_idx;
                 DELETE FROM migration WHERE id = '0022_automation';
                 INSERT INTO schedule (
                   id, session_id, name, when_json, tz, action_json, status,
                   next_due_at, ends_at, remaining_runs, run_count,
                   last_fired_at, last_outcome, time_created, time_updated
                 ) VALUES (
                   'sch_corrupt', 'ses_s1', 'bad', '{not-json', 'UTC',
                   '{\"type\":\"prompt\",\"prompt\":\"x\"}', 'active',
                   1234, NULL, NULL, 0, NULL, NULL, 5000000, 5000000
                 );",
            )
            .expect("rollback 0022");
    }

    let store = Store::open(&path).await.expect("upgrade to 0022");
    // Legacy schedule rows remain intact (verify valid rows through Store and
    // raw row count including the intentionally corrupt row).
    assert!(
        store
            .get_schedule(&sch_in_id)
            .await
            .expect("get in")
            .is_some()
    );
    assert!(
        store
            .get_schedule(&sch_every_id)
            .await
            .expect("get every")
            .is_some()
    );
    assert!(
        store
            .get_schedule(&sch_capped_id)
            .await
            .expect("get capped")
            .is_some()
    );
    assert!(
        store
            .get_schedule(&sch_done_id)
            .await
            .expect("get done")
            .is_some()
    );
    {
        let connection = rusqlite::Connection::open(&path).expect("raw connection");
        let count: i64 = connection
            .query_row("SELECT count(*) FROM schedule", [], |row| row.get(0))
            .expect("schedule count");
        assert_eq!(count, 5);
    }

    let migrated: Vec<AutomationRow> = store
        .list_automations(None, None, None)
        .await
        .expect("list migrated");
    let expected_in = format!("aut_{}", &sch_in_id[4..]);
    let expected_every = format!("aut_{}", &sch_every_id[4..]);
    let expected_capped = format!("aut_{}", &sch_capped_id[4..]);
    let expected_done = format!("aut_{}", &sch_done_id[4..]);
    let ids: Vec<&str> = migrated.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            expected_in.as_str(),
            expected_every.as_str(),
            expected_done.as_str()
        ]
    );
    assert!(!ids.contains(&expected_capped.as_str()));
    assert!(!ids.contains(&"aut_corrupt"));

    let in_row = &migrated[0];
    assert_eq!(in_row.project_id, ProjectId::from_wire("prj_1"));
    assert_eq!(in_row.directory, "/tmp/one");
    assert_eq!(in_row.name, "oneshot");
    assert_eq!(
        in_row.trigger,
        AutomationTrigger::At {
            at: "1300000".to_owned(),
            tz: Some("UTC".to_owned()),
        }
    );
    assert_eq!(
        in_row.action,
        AutomationAction::Prompt {
            prompt: "ping".to_owned(),
            to: AutomationTarget::Session(SessionTarget {
                session: SessionId::from_wire("ses_s1"),
            }),
        }
    );

    let every_row = &migrated[1];
    assert_eq!(every_row.name, sch_every_id);
    assert_eq!(
        every_row.trigger,
        AutomationTrigger::Every {
            every: "2 hours".to_owned(),
            tz: Some("UTC".to_owned()),
        }
    );

    let done_row = &migrated[2];
    assert_eq!(done_row.status, AutomationStatus::Done);
    assert_eq!(done_row.last_outcome, Some(AutomationOutcome::Fired));
    assert_eq!(done_row.run_count, 1);

    drop(store);
    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    assert_eq!(checksums_without_0022(&connection), before_checksums);
    drop(connection);

    // Reopening is idempotent.
    let reopened = Store::open(&path).await.expect("reopen");
    assert_eq!(
        reopened
            .list_automations(None, None, None)
            .await
            .expect("list again")
            .len(),
        3
    );
    drop(reopened);
    let connection = rusqlite::Connection::open(&path).expect("raw connection");
    assert_eq!(checksums_without_0022(&connection), before_checksums);
}

#[tokio::test]
async fn automation_crud_filters_due_and_next_due_at() {
    let store = Store::open_memory().await.expect("memory store");

    let mut a1 = base_new("aut_1", "prj_a", "/dir/a", "first", 1_000);
    a1.session_id = Some(SessionId::from_wire("ses_a"));
    a1.next_due_at = Some(5_000);
    a1.expires_at = Some(99_000);
    a1.event_position = Some(AutomationEventPosition {
        agent: "general".to_owned(),
        cursor: Some("cur_1".to_owned()),
    });
    let created1 = store.create_automation(a1).await.expect("create a1");
    assert_eq!(
        created1.event_position,
        Some(AutomationEventPosition {
            agent: "general".to_owned(),
            cursor: Some("cur_1".to_owned()),
        })
    );
    let info1 = created1.to_info(Some(false));
    assert!(info1.failures.is_none());
    assert_eq!(info1.running, Some(false));

    let mut a2 = base_new("aut_2", "prj_a", "/dir/b", "backed off", 2_000);
    a2.next_due_at = Some(4_000);
    store.create_automation(a2).await.expect("create a2");
    // Push retry_at past next_due_at so a2 waits until 12_000.
    let updated2 = store
        .update_automation(
            &AutomationId::from_wire("aut_2"),
            AutomationUpdate {
                retry_at: Some(Some(12_000)),
                failures: Some(2),
                ..Default::default()
            },
            2_100,
        )
        .await
        .expect("update a2")
        .expect("exists");
    assert_eq!(updated2.retry_at, Some(12_000));
    assert_eq!(updated2.failures, 2);
    assert_eq!(updated2.to_info(None).failures, Some(2));

    // Paused and event (next_due_at = None) rows are ignored by due queries.
    let mut paused = base_new("aut_3", "prj_b", "/dir/a", "paused", 3_000);
    paused.status = AutomationStatus::Paused;
    paused.next_due_at = Some(1_000);
    store
        .create_automation(paused)
        .await
        .expect("create paused");

    let mut event = base_new("aut_4", "prj_b", "/dir/a", "event", 4_000);
    event.trigger = AutomationTrigger::Event {
        server: "gh".to_owned(),
        event: "push".to_owned(),
        args: None,
    };
    event.next_due_at = None;
    store.create_automation(event).await.expect("create event");

    // Filters and oldest-first ordering.
    let by_proj = store
        .list_automations(Some(&ProjectId::from_wire("prj_a")), None, None)
        .await
        .expect("by project");
    assert_eq!(
        by_proj.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["aut_1", "aut_2"]
    );
    let by_session = store
        .list_automations(None, Some(&SessionId::from_wire("ses_a")), None)
        .await
        .expect("by session");
    assert_eq!(by_session.len(), 1);
    assert_eq!(by_session[0].id.as_str(), "aut_1");
    let by_dir = store
        .list_automations(None, None, Some("/dir/a"))
        .await
        .expect("by dir");
    assert_eq!(
        by_dir.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["aut_1", "aut_3", "aut_4"]
    );

    // At 6_000, aut_1 is due while aut_2 is suppressed by retry_at = 12_000.
    let due = store.due_automations(6_000, 10).await.expect("due at 6000");
    assert_eq!(
        due.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["aut_1"]
    );
    assert_eq!(
        store.next_automation_due_at(1_000).await.expect("next due"),
        Some(5_000)
    );

    // Pause aut_1; next wake time must jump to aut_2's retry_at (12_000).
    let cleared = store
        .update_automation(
            &AutomationId::from_wire("aut_1"),
            AutomationUpdate {
                status: Some(AutomationStatus::Paused),
                expires_at: Some(None),
                ..Default::default()
            },
            6_500,
        )
        .await
        .expect("clear")
        .expect("exists");
    assert_eq!(cleared.expires_at, None);
    assert_eq!(cleared.next_due_at, Some(5_000));
    assert_eq!(
        store
            .next_automation_due_at(6_500)
            .await
            .expect("next due after pause"),
        Some(12_000)
    );
    assert!(
        store
            .due_automations(11_999, 10)
            .await
            .expect("before retry")
            .is_empty()
    );
    assert_eq!(
        store
            .due_automations(12_000, 10)
            .await
            .expect("at retry")
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["aut_2"]
    );
}

#[tokio::test]
async fn automation_settle_optimistic_concurrency_and_output_bounding() {
    let store = Store::open_memory().await.expect("memory store");
    let id = AutomationId::from_wire("aut_settle");
    store
        .create_automation(base_new("aut_settle", "prj_1", "/tmp", "settle", 1_000))
        .await
        .expect("create");

    let oversized = format!("{}-tail", "x".repeat(AUTOMATION_MAX_OUTPUT_BYTES + 100));
    let settled = store
        .settle_automation(
            &id,
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(120_000),
                run_count: 1,
                failures: 0,
                last_run_at: Some(61_000),
                last_message_id: Some(MessageId::from_wire("msg_1")),
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: Some(oversized),
                retry_at: None,
                state: Some(json!({ "cursor": 7 })),
                time_updated: 61_000,
            },
        )
        .await
        .expect("settle");
    assert!(settled);

    let after = store
        .get_automation(&id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(after.run_count, 1);
    assert_eq!(after.state, Some(json!({ "cursor": 7 })));
    let out = after.last_output.expect("bounded output");
    assert!(out.len() <= AUTOMATION_MAX_OUTPUT_BYTES);
    assert!(out.ends_with("-tail"));

    // Stale expected_run_count is rejected.
    let stale = store
        .settle_automation(
            &id,
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(180_000),
                run_count: 2,
                failures: 0,
                last_run_at: Some(62_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 62_000,
            },
        )
        .await
        .expect("stale settle");
    assert!(!stale);

    // Pause, then confirm even_if_paused gating.
    store
        .update_automation(
            &id,
            AutomationUpdate {
                status: Some(AutomationStatus::Paused),
                ..Default::default()
            },
            63_000,
        )
        .await
        .expect("pause");
    let blocked = store
        .settle_automation(
            &id,
            1,
            false,
            AutomationSettle {
                status: AutomationStatus::Paused,
                next_due_at: None,
                run_count: 2,
                failures: 0,
                last_run_at: Some(64_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Skipped),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 64_000,
            },
        )
        .await
        .expect("blocked settle");
    assert!(!blocked);

    let allowed = store
        .settle_automation(
            &id,
            1,
            true,
            AutomationSettle {
                status: AutomationStatus::Done,
                next_due_at: None,
                run_count: 2,
                failures: 0,
                last_run_at: Some(65_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Expired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 65_000,
            },
        )
        .await
        .expect("allowed settle");
    assert!(allowed);

    // Once done, even_if_paused still rejects further settles.
    let after_done = store
        .settle_automation(
            &id,
            2,
            true,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(999_000),
                run_count: 3,
                failures: 0,
                last_run_at: Some(66_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 66_000,
            },
        )
        .await
        .expect("after done");
    assert!(!after_done);
}

#[tokio::test]
async fn pending_rewake_sessions_joins_session_inbox_including_done_oneshot() {
    let store = Store::open_memory().await.expect("memory store");
    seed_session(&store, "ses_target").await;
    seed_session(&store, "ses_other").await;

    store
        .enqueue(NewInbox {
            id: "msg_queued".to_owned(),
            session_id: "ses_target".to_owned(),
            kind: "user".to_owned(),
            payload: json!({ "text": "wake up" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue");

    let mut one_shot = base_new("aut_once", "prj_1", "/tmp/one", "oneshot", 1_000);
    one_shot.session_id = Some(SessionId::from_wire("ses_other"));
    store.create_automation(one_shot).await.expect("create");
    assert!(
        store
            .settle_automation(
                &AutomationId::from_wire("aut_once"),
                0,
                false,
                AutomationSettle {
                    status: AutomationStatus::Done,
                    next_due_at: None,
                    run_count: 1,
                    failures: 0,
                    last_run_at: Some(2_000),
                    last_message_id: Some(MessageId::from_wire("msg_queued")),
                    last_outcome: Some(AutomationOutcome::Fired),
                    last_output: None,
                    retry_at: None,
                    state: None,
                    time_updated: 2_000,
                },
            )
            .await
            .expect("settle")
    );

    let ghost = base_new("aut_ghost", "prj_1", "/tmp/one", "ghost", 1_500);
    store.create_automation(ghost).await.expect("create ghost");
    store
        .settle_automation(
            &AutomationId::from_wire("aut_ghost"),
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(9_000),
                run_count: 1,
                failures: 0,
                last_run_at: Some(2_500),
                last_message_id: Some(MessageId::from_wire("msg_missing")),
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 2_500,
            },
        )
        .await
        .expect("settle ghost");

    assert_eq!(
        store
            .pending_automation_rewake_sessions()
            .await
            .expect("rewake"),
        vec![SessionId::from_wire("ses_target")]
    );

    store
        .cancel_inbox("ses_target", "msg_queued")
        .await
        .expect("cancel");
    assert!(
        store
            .pending_automation_rewake_sessions()
            .await
            .expect("rewake after cancel")
            .is_empty()
    );
}

#[tokio::test]
async fn automation_runs_order_cap_output_bound_and_prune_beyond_100() {
    let store = Store::open_memory().await.expect("memory store");
    let id = AutomationId::from_wire("aut_runs");
    store
        .create_automation(base_new("aut_runs", "prj_1", "/tmp", "history", 1_000))
        .await
        .expect("create");

    for idx in 1..=120_i64 {
        let output = if idx == 120 {
            Some(format!(
                "{}-end",
                "y".repeat(AUTOMATION_MAX_OUTPUT_BYTES + 50)
            ))
        } else {
            Some(format!("run {idx}"))
        };
        store
            .record_automation_run(AutomationRunRecord {
                id: format!("run_{idx:03}"),
                automation_id: id.clone(),
                cause: AutomationRunCause::Scheduled,
                started_at: 10_000 + idx,
                finished_at: Some(10_050 + idx),
                duration_ms: Some(50),
                outcome: AutomationOutcome::Fired,
                output,
                session_id: None,
                message_id: None,
                job_id: None,
            })
            .await
            .expect("record");
    }

    let default_page = store.list_automation_runs(&id, 0).await.expect("default");
    assert_eq!(default_page.len(), 50);
    assert_eq!(default_page[0].id, "run_120");
    let newest_out = default_page[0].output.as_deref().expect("output");
    assert!(newest_out.len() <= AUTOMATION_MAX_OUTPUT_BYTES);
    assert!(newest_out.ends_with("-end"));

    let full = store.list_automation_runs(&id, 200).await.expect("clamped");
    assert_eq!(full.len(), 100);
    assert_eq!(full[0].id, "run_120");
    assert_eq!(full[99].id, "run_021");
}

fn checksums_without_0022(connection: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare("SELECT id, checksum FROM migration WHERE id != '0022_automation' ORDER BY id")
        .expect("prepare checksum probe");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query checksums")
        .collect::<Result<Vec<_>, _>>()
        .expect("checksums")
}

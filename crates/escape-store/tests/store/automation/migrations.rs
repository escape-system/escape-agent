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

use std::{path::PathBuf, sync::Arc, time::Duration};

use escape_jobs::{JobConfig, JobKind, JobScheduleSpec, JobService, JobState, NewJob};

use crate::support::{RecordingEvents, RecordingRunner, TestClock, new_cmd};

#[tokio::test]
async fn scheduled_prompt_and_repeating_timer_fire_and_reschedule() {
    let clock = TestClock::new(50_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events.clone(), clock.clone());

    let id = svc
        .enqueue(
            "prompt".to_owned(),
            NewJob {
                kind: JobKind::Prompt,
                command: String::new(),
                cwd: PathBuf::from("/repo"),
                priority: 0,
                owner_session: Some("ses_timer".to_owned()),
                notify_session_id: Some("ses_timer".to_owned()),
                notify_on_finish: true,
                prompt: Some("check build status".to_owned()),
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: Some(JobScheduleSpec {
                    every_ms: Some(5_000),
                    max_runs: Some(2),
                    ..Default::default()
                }),
            },
        )
        .await
        .expect("schedule");

    assert_eq!(svc.tick_due().await, 0);
    clock.advance(5_000);
    assert_eq!(svc.tick_due().await, 1);
    assert!(matches!(
        svc.job(&id).await.expect("still scheduled").state,
        JobState::Scheduled { run_at_ms: 60_000 }
    ));

    clock.advance(5_000);
    assert_eq!(svc.tick_due().await, 1);
    assert!(matches!(
        svc.job(&id).await.expect("done").state,
        JobState::Succeeded { exit: 0 }
    ));
    let prompts = events.prompts.lock().expect("prompts");
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0], (id.clone(), "check build status".to_owned(), 1));
    assert_eq!(prompts[1], (id, "check build status".to_owned(), 2));
}

#[tokio::test]
async fn repeating_command_respects_max_runs() {
    let clock = TestClock::new(10_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events, clock.clone());

    let first_id = svc
        .enqueue(
            "default".to_owned(),
            NewJob {
                schedule: Some(JobScheduleSpec {
                    every_ms: Some(5_000),
                    max_runs: Some(2),
                    ..Default::default()
                }),
                ..new_cmd("echo repeat-cmd")
            },
        )
        .await
        .expect("enqueue repeating cmd");

    clock.advance(5_000);
    assert_eq!(svc.tick_due().await, 1);
    let run1 = svc
        .wait(&first_id, Duration::from_secs(2))
        .await
        .expect("run1");
    assert!(matches!(run1.state, JobState::Succeeded { exit: 0 }));
    assert_eq!(run1.run_count, 1);

    let repeat_id = svc
        .jobs(None, true)
        .await
        .into_iter()
        .find(|j| j.id != first_id)
        .expect("repeat scheduled job")
        .id;

    clock.advance(5_000);
    assert_eq!(svc.tick_due().await, 1);
    let run2 = svc
        .wait(&repeat_id, Duration::from_secs(2))
        .await
        .expect("run2");
    assert!(matches!(run2.state, JobState::Succeeded { exit: 0 }));
    assert_eq!(run2.run_count, 2);
    assert_eq!(
        svc.jobs(None, true).await.len(),
        2,
        "max_runs=2 must stop after second run"
    );
}

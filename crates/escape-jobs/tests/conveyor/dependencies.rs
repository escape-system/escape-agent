use std::{path::PathBuf, sync::Arc, time::Duration};

use escape_jobs::{JobConfig, JobKind, JobRecord, JobService, JobState};

use crate::support::{
    MemorySource, RecordingEvents, RecordingRunner, TestClock, legacy_ticket_record, new_cmd,
};

#[tokio::test]
async fn dependency_chain_unlocks_and_cascades_failure() {
    let clock = TestClock::new(1_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner.clone(), events.clone(), clock);

    let mut first = new_cmd("echo step1");
    first.hold = true;
    let first_id = svc
        .enqueue("default".to_owned(), first)
        .await
        .expect("first");

    let mut second = new_cmd("echo step2");
    second.depends_on = vec![first_id.clone()];
    let second_id = svc
        .enqueue("default".to_owned(), second)
        .await
        .expect("second");
    assert!(matches!(
        svc.job(&second_id).await.expect("second").state,
        JobState::WaitingDep { .. }
    ));

    svc.release(&first_id).await.expect("release");
    let done = svc
        .wait(&second_id, Duration::from_secs(2))
        .await
        .expect("second finished");
    assert!(matches!(done.state, JobState::Succeeded { exit: 0 }));

    // Failing upstream cascades to dependent.
    *runner.fail_matching.lock().expect("fail") = Some("boom".to_owned());
    let bad = new_cmd("boom");
    let bad_id = svc.enqueue("default".to_owned(), bad).await.expect("bad");
    let mut blocked = new_cmd("echo after-boom");
    blocked.depends_on = vec![bad_id];
    let blocked_id = svc
        .enqueue("default".to_owned(), blocked)
        .await
        .expect("blocked");
    let blocked_done = svc
        .wait(&blocked_id, Duration::from_secs(2))
        .await
        .expect("cascade");
    assert!(matches!(
        blocked_done.state,
        JobState::Failed { exit: -1, .. }
    ));
}

#[tokio::test]
async fn unsubscribe_and_restore_settle_waiting_dependents() {
    let clock = TestClock::new(30_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner.clone(), events, clock.clone());

    // 3) Unsubscribe failing last subscriber cancels job and cascades to WaitingDep dependent.
    let mut solo = new_cmd("echo solo");
    solo.hold = true;
    let solo_id = svc.enqueue("default".to_owned(), solo).await.expect("solo");
    let mut blocked = new_cmd("echo blocked-by-unsub");
    blocked.depends_on = vec![solo_id.clone()];
    let blocked_id = svc
        .enqueue("default".to_owned(), blocked)
        .await
        .expect("blocked");
    let still_active = svc.unsubscribe(&solo_id, "ses_1").await.expect("unsub");
    assert!(!still_active);
    let blocked_done = svc
        .wait(&blocked_id, Duration::from_secs(2))
        .await
        .expect("cascade unsub");
    assert!(matches!(blocked_done.state, JobState::Failed { .. }));

    // 4) Restore settles WaitingDep whose upstream dependency already succeeded.
    let ok_rec = JobRecord {
        id: "job_90".to_owned(),
        depends_on: Vec::new(),
        ..legacy_ticket_record()
    };
    let waiting_rec = JobRecord {
        id: "job_91".to_owned(),
        kind: JobKind::Command,
        lane: "default".to_owned(),
        command: "echo restored-child".to_owned(),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: None,
        notify_session_id: None,
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        state: JobState::WaitingDep {
            depends_on: vec!["job_90".to_owned()],
        },
        depends_on: vec!["job_90".to_owned()],
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: 900_000,
        started_ms: None,
        finished_ms: None,
        output_path: None,
        subscribers: Vec::new(),
        metadata: None,
    };
    let restored = JobService::restore(
        JobConfig::default(),
        runner,
        Arc::new(RecordingEvents::default()),
        clock,
        Arc::new(MemorySource(vec![ok_rec, waiting_rec])),
    )
    .await
    .expect("restore");
    let restored_child = restored
        .wait("job_91", Duration::from_secs(2))
        .await
        .expect("restored dep unlocked");
    assert!(matches!(
        restored_child.state,
        JobState::Succeeded { exit: 0 }
    ));
}

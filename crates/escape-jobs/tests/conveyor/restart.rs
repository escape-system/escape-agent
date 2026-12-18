use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use escape_jobs::{JobConfig, JobError, JobRecord, JobService, JobState, RestartRequest};

use crate::support::{
    MemorySource, RecordingEvents, RecordingRunner, TestClock, TestRestartHook,
    legacy_ticket_record, new_cmd,
};

#[tokio::test]
async fn restart_checkpoints_before_hook_and_emits_wakeup_on_restore() {
    let clock = TestClock::new(1_000_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let hook = Arc::new(TestRestartHook::default());
    let svc = JobService::new(
        JobConfig::default(),
        runner.clone(),
        events.clone(),
        clock.clone(),
    )
    .with_restart_hook(hook.clone());

    let gate = svc
        .enqueue(
            "cargo:repo".to_owned(),
            new_cmd("cargo test -p escape-jobs"),
        )
        .await
        .expect("gate");
    let restart_job = svc
        .request_restart(RestartRequest {
            session_id: Some("ses_main".to_owned()),
            reason: Some("apply v0.5 binary".to_owned()),
            resume_prompt: Some("Resume verification after restart".to_owned()),
            cwd: PathBuf::from("/repo"),
            delay_ms: None,
            depends_on: vec![gate],
        })
        .await
        .expect("restart");

    for _ in 0..40 {
        if hook.called.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hook.called.load(Ordering::SeqCst));
    assert!(
        events
            .sync_persisted
            .lock()
            .expect("sync")
            .iter()
            .any(|s| s == &format!("{}:pending_restart", restart_job.id)),
        "pending_restart must persist synchronously before hook fires"
    );

    svc.shutdown().await;
    let persisted = svc.job(&restart_job.id).await.expect("restart row");
    assert!(matches!(persisted.state, JobState::PendingRestart));

    let boot_clock = TestClock::new(1_003_500);
    let pending_record: JobRecord =
        serde_json::from_value(serde_json::to_value(&persisted).expect("json")).expect("record");
    let restored = JobService::restore(
        JobConfig::default(),
        runner,
        Arc::new(RecordingEvents::default()),
        boot_clock,
        Arc::new(MemorySource(vec![legacy_ticket_record(), pending_record])),
    )
    .await
    .expect("restore");

    let wakeups = restored.take_restart_wakeups().await;
    assert_eq!(wakeups.len(), 1);
    assert_eq!(wakeups[0].job_id, restart_job.id);
    assert_eq!(wakeups[0].notify_session_id.as_deref(), Some("ses_main"));
    assert_eq!(
        wakeups[0].resume_prompt.as_deref(),
        Some("Resume verification after restart")
    );
    assert_eq!(wakeups[0].downtime_ms, 3_500);
    assert!(matches!(
        restored.job(&restart_job.id).await.expect("postboot").state,
        JobState::Succeeded { exit: 0 }
    ));
    let next_id = restored
        .enqueue("default".to_owned(), new_cmd("echo next"))
        .await
        .expect("next");
    assert_eq!(next_id, "job_11");
    let _ = Arc::<AtomicUsize>::default();
    let _ = JobError::Shutdown;
}

#[tokio::test]
async fn duplicate_request_restart_returns_existing_pending_restart() {
    let clock = TestClock::new(1_000_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let hook = Arc::new(TestRestartHook::default());
    let svc = JobService::new(JobConfig::default(), runner, events, clock).with_restart_hook(hook);

    let first = svc
        .request_restart(RestartRequest {
            session_id: Some("ses_f1".to_owned()),
            reason: Some("first".to_owned()),
            resume_prompt: None,
            cwd: PathBuf::from("/repo"),
            delay_ms: None,
            depends_on: Vec::new(),
        })
        .await
        .expect("first restart");
    let second = svc
        .request_restart(RestartRequest {
            session_id: Some("ses_f2".to_owned()),
            reason: Some("second".to_owned()),
            resume_prompt: None,
            cwd: PathBuf::from("/repo"),
            delay_ms: None,
            depends_on: Vec::new(),
        })
        .await
        .expect("second restart deduped");
    assert_eq!(first.id, second.id);
}

//! Offline deterministic tests for conveyor scheduling, timers, dependencies,
//! merge/split/hold/release, and durable self-restart checkpoints + wakeups.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use oc_jobs::{
    BoxFuture, Clock, Job, JobConfig, JobError, JobEvents, JobKind, JobRecord, JobRunner,
    JobScheduleSpec, JobService, JobSource, JobState, MergeRequest, NewJob, RestartHook,
    RestartRequest, RestoreError, RunnerResult, SplitRequest,
};

#[derive(Debug)]
struct TestClock(AtomicI64);

impl TestClock {
    fn new(now: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(now)))
    }

    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn mono_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Default)]
struct RecordingEvents {
    changed: StdMutex<Vec<Job>>,
    prompts: StdMutex<Vec<(String, String, u32)>>,
    sync_persisted: StdMutex<Vec<String>>,
}

impl JobEvents for RecordingEvents {
    fn changed(&self, job: &Job) {
        self.changed.lock().expect("changed").push(job.clone());
    }

    fn persist_sync<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.sync_persisted
            .lock()
            .expect("sync")
            .push(format!("{}:{}", job.id, job.state.label()));
        Box::pin(async { Ok(()) })
    }

    fn prompt_due(&self, job: &Job, run_number: u32, _due_ms: i64) {
        self.prompts.lock().expect("prompts").push((
            job.id.clone(),
            job.prompt.clone().unwrap_or_default(),
            run_number,
        ));
    }
}

#[derive(Debug, Default)]
struct RecordingRunner {
    executed: StdMutex<Vec<String>>,
    fail_matching: StdMutex<Option<String>>,
}

impl JobRunner for RecordingRunner {
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.executed
            .lock()
            .expect("executed")
            .push(job.command.clone());
        let fail = self
            .fail_matching
            .lock()
            .expect("fail")
            .as_ref()
            .is_some_and(|needle| job.command.contains(needle));
        Box::pin(async move {
            if fail {
                RunnerResult::failure(1, "simulated failure")
            } else {
                RunnerResult::success()
            }
        })
    }
}

#[derive(Debug, Default)]
struct TestRestartHook {
    triggered: StdMutex<Vec<String>>,
    called: AtomicBool,
}

impl RestartHook for TestRestartHook {
    fn request_restart<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.triggered
            .lock()
            .expect("triggered")
            .push(job.id.clone());
        self.called.store(true, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

struct MemorySource(Vec<JobRecord>);

impl JobSource for MemorySource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        let rows = self.0.clone();
        Box::pin(async move { Ok(rows) })
    }
}

fn new_cmd(cmd: &str) -> NewJob {
    NewJob {
        kind: JobKind::Command,
        command: cmd.to_owned(),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: Some("ses_1".to_owned()),
        notify_session_id: Some("ses_1".to_owned()),
        notify_on_finish: true,
        prompt: None,
        reason: None,
        label: None,
        tree_rev: None,
        depends_on: Vec::new(),
        hold: false,
        schedule: None,
    }
}

#[tokio::test]
async fn hold_merge_split_and_transparent_wait_work() {
    let clock = TestClock::new(10_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner.clone(), events.clone(), clock);

    let mut j1 = new_cmd("cargo test -p a");
    j1.hold = true;
    let id1 = svc.enqueue("cargo:repo".to_owned(), j1).await.expect("j1");

    let mut j2 = new_cmd("cargo test -p b");
    j2.hold = true;
    j2.owner_session = Some("ses_2".to_owned());
    j2.notify_session_id = Some("ses_2".to_owned());
    let id2 = svc.enqueue("cargo:repo".to_owned(), j2).await.expect("j2");

    assert!(runner.executed.lock().expect("exec").is_empty());

    // Merge two held jobs into a held compound job, then release it.
    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![id1.clone(), id2.clone()],
            command: None,
            separator: None,
            priority: Some(5),
            owner_session: None,
            label: Some("merged-tests".to_owned()),
            hold: true,
        })
        .await
        .expect("merge");
    assert_eq!(merged.command, "cargo test -p a && cargo test -p b");
    assert_eq!(merged.priority, 5);
    assert!(matches!(merged.state, JobState::Held));
    assert!(merged.subscribers.contains(&"ses_1".to_owned()));
    assert!(merged.subscribers.contains(&"ses_2".to_owned()));

    // Waiter on original id1 follows Merged -> merged.id seamlessly when released.
    let waiter = svc.clone();
    let wait_handle = tokio::spawn(async move {
        waiter
            .wait(&id1, Duration::from_secs(2))
            .await
            .expect("merged wait")
    });
    svc.release(&merged.id).await.expect("release");
    let finished = wait_handle.await.expect("join");
    assert_eq!(finished.id, merged.id);
    assert!(matches!(finished.state, JobState::Succeeded { exit: 0 }));

    // Split a held job sequentially.
    let mut big = new_cmd("cargo fmt && cargo clippy && cargo test");
    big.hold = true;
    let big_id = svc
        .enqueue("cargo:repo".to_owned(), big)
        .await
        .expect("big");
    let children = svc
        .split_job(SplitRequest {
            job_id: big_id.clone(),
            commands: vec!["cargo fmt --check".to_owned(), "cargo clippy".to_owned()],
            sequential: true,
            priority: None,
            reason: Some("isolate failure".to_owned()),
        })
        .await
        .expect("split");
    assert_eq!(children.len(), 2);
    assert_eq!(children[1].depends_on, vec![children[0].id.clone()]);
    assert!(matches!(
        svc.job(&big_id).await.expect("parent").state,
        JobState::Cancelled
    ));
}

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

fn legacy_ticket_record() -> JobRecord {
    JobRecord {
        id: "tkt_10".to_owned(),
        kind: JobKind::Command,
        lane: "default".to_owned(),
        command: "echo old".to_owned(),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: None,
        notify_session_id: None,
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        state: JobState::Succeeded { exit: 0 },
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: 900_000,
        started_ms: Some(900_100),
        finished_ms: Some(900_200),
        output_path: None,
        subscribers: Vec::new(),
        metadata: None,
    }
}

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
        .enqueue("cargo:repo".to_owned(), new_cmd("cargo test -p oc-jobs"))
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

struct GateRunner {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl JobRunner for GateRunner {
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        let is_gate = job.command == "echo gate";
        Box::pin(async move {
            if is_gate {
                self.started.notify_one();
                self.release.notified().await;
            }
            RunnerResult::success()
        })
    }
}

#[tokio::test]
async fn queue_full_backoff_avoids_busy_spin_and_waiting_dep_deadlock() {
    let gate_runner = Arc::new(GateRunner {
        started: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let full_clock = TestClock::new(20_000);
    let mut cfg = JobConfig::default().with_lane("default", 1);
    cfg.max_queue = 1;
    let full_svc = JobService::new(
        cfg,
        gate_runner.clone(),
        Arc::new(RecordingEvents::default()),
        full_clock.clone(),
    );

    let gate_id = full_svc
        .enqueue("default".to_owned(), new_cmd("echo gate"))
        .await
        .expect("gate");
    gate_runner.started.notified().await;
    let occupant_id = full_svc
        .enqueue("default".to_owned(), new_cmd("echo occupant"))
        .await
        .expect("occupant fills queue");

    let sched_id = full_svc
        .enqueue(
            "default".to_owned(),
            NewJob {
                schedule: Some(JobScheduleSpec {
                    delay_ms: Some(100),
                    ..Default::default()
                }),
                ..new_cmd("echo sched-full")
            },
        )
        .await
        .expect("sched");

    let mut blocker = new_cmd("echo blocker");
    blocker.hold = true;
    let blocker_id = full_svc
        .enqueue("cargo:repo".to_owned(), blocker)
        .await
        .expect("blocker");
    let mut dep_full = new_cmd("echo dep-full");
    dep_full.depends_on = vec![blocker_id.clone()];
    let dep_id = full_svc
        .enqueue("default".to_owned(), dep_full)
        .await
        .expect("dep");

    full_clock.advance(100);
    assert_eq!(full_svc.tick_due().await, 0);
    assert!(matches!(
        full_svc.job(&sched_id).await.expect("sched backoff").state,
        JobState::Scheduled { run_at_ms: 21_100 }
    ));

    full_svc.release(&blocker_id).await.expect("release");
    let _ = full_svc
        .wait(&blocker_id, Duration::from_secs(2))
        .await
        .expect("blocker done");
    assert!(matches!(
        full_svc.job(&dep_id).await.expect("dep backoff").state,
        JobState::Scheduled { run_at_ms: 21_100 }
    ));

    gate_runner.release.notify_waiters();
    let _ = full_svc
        .wait(&gate_id, Duration::from_secs(2))
        .await
        .expect("gate done");
    let _ = full_svc
        .wait(&occupant_id, Duration::from_secs(2))
        .await
        .expect("occupant done");
}

#[tokio::test]
async fn waiting_dependents_retarget_on_merge_and_split() {
    let clock = TestClock::new(30_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events, clock);

    // 1) Merge retargets existing WaitingDep dependent.
    let mut a = new_cmd("echo a");
    a.hold = true;
    let a_id = svc.enqueue("cargo:repo".to_owned(), a).await.expect("a");
    let mut b = new_cmd("echo b");
    b.hold = true;
    let b_id = svc.enqueue("cargo:repo".to_owned(), b).await.expect("b");
    let mut after_merge = new_cmd("echo after-merge");
    after_merge.depends_on = vec![a_id.clone()];
    let after_merge_id = svc
        .enqueue("default".to_owned(), after_merge)
        .await
        .expect("after_merge");

    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![a_id, b_id],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: true,
        })
        .await
        .expect("merge");
    assert!(matches!(
        svc.job(&after_merge_id).await.expect("retargeted").state,
        JobState::WaitingDep { ref depends_on } if depends_on == std::slice::from_ref(&merged.id)
    ));
    svc.release(&merged.id).await.expect("release merged");
    let merged_dep_done = svc
        .wait(&after_merge_id, Duration::from_secs(2))
        .await
        .expect("after_merge done");
    assert!(matches!(
        merged_dep_done.state,
        JobState::Succeeded { exit: 0 }
    ));

    // 2) Split retargets existing WaitingDep dependent to split children.
    let mut parent = new_cmd("echo p1 && echo p2");
    parent.hold = true;
    let parent_id = svc
        .enqueue("cargo:repo".to_owned(), parent)
        .await
        .expect("parent");
    let mut after_split = new_cmd("echo after-split");
    after_split.depends_on = vec![parent_id.clone()];
    let after_split_id = svc
        .enqueue("default".to_owned(), after_split)
        .await
        .expect("after_split");
    let children = svc
        .split_job(SplitRequest {
            job_id: parent_id,
            commands: vec!["echo p1".to_owned(), "echo p2".to_owned()],
            sequential: true,
            priority: None,
            reason: None,
        })
        .await
        .expect("split");
    svc.release(&children[0].id)
        .await
        .expect("release first child");
    let split_dep_done = svc
        .wait(&after_split_id, Duration::from_secs(2))
        .await
        .expect("after_split done");
    assert!(matches!(
        split_dep_done.state,
        JobState::Succeeded { exit: 0 }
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

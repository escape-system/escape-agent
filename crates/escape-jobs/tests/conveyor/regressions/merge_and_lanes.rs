use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobError, JobEvents, JobKind, JobRecord, JobRunner, JobScheduleSpec,
    JobService, JobState, MergeRequest, NewJob, RunnerResult, SplitRequest,
};
use serde_json::json;
use tokio::sync::{Notify, Semaphore, watch};

use crate::support::{
    MemorySource, RecordingEvents, RecordingRunner, TestClock, legacy_ticket_record, new_cmd,
};

fn base_record(id: &str, state: JobState) -> JobRecord {
    JobRecord {
        id: id.to_owned(),
        state,
        ..legacy_ticket_record()
    }
}

struct BarrierRunner {
    active: AtomicUsize,
    peak: AtomicUsize,
    active_tx: watch::Sender<usize>,
    release: Semaphore,
}

impl BarrierRunner {
    fn new() -> Arc<Self> {
        let (active_tx, _rx) = watch::channel(0);
        Arc::new(Self {
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            active_tx,
            release: Semaphore::new(0),
        })
    }

    async fn wait_active(&self, target: usize) {
        let mut rx = self.active_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if *rx.borrow_and_update() >= target {
                    return;
                }
                rx.changed().await.expect("watch open");
            }
        })
        .await
        .expect("timed out waiting for active runners");
    }

    fn release_n(&self, count: usize) {
        self.release.add_permits(count);
    }
}

impl JobRunner for BarrierRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async move {
            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(cur, Ordering::SeqCst);
            let _ = self.active_tx.send(cur);
            let permit = self.release.acquire().await.expect("semaphore open");
            permit.forget();
            let after = self.active.fetch_sub(1, Ordering::SeqCst) - 1;
            let _ = self.active_tx.send(after);
            RunnerResult::success()
        })
    }
}

struct QueueCheckEvents {
    service: StdMutex<Option<JobService>>,
    seen_before_prune: StdMutex<Vec<(String, bool)>>,
    notify_changed: Notify,
}

impl Default for QueueCheckEvents {
    fn default() -> Self {
        Self {
            service: StdMutex::new(None),
            seen_before_prune: StdMutex::new(Vec::new()),
            notify_changed: Notify::new(),
        }
    }
}

impl JobEvents for QueueCheckEvents {
    fn changed(&self, job: &Job) {
        if !job.state.is_terminal() {
            return;
        }
        let svc = self.service.lock().expect("svc").clone();
        if let Some(svc) = svc {
            let exists = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(svc.job(&job.id))
            })
            .is_some();
            self.seen_before_prune
                .lock()
                .expect("seen")
                .push((job.id.clone(), exists));
            self.notify_changed.notify_one();
        }
    }
}

#[tokio::test]
async fn suppress_follows_merges_preserves_owner_and_is_silent_on_terminal_jobs() {
    let clock = TestClock::new(10_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events.clone(), clock);

    let mut s1 = new_cmd("echo one");
    s1.hold = true;
    s1.owner_session = Some("ses_a".to_owned());
    s1.notify_session_id = Some("ses_a".to_owned());
    let id1 = svc.enqueue("default".to_owned(), s1).await.expect("s1");

    let mut s2 = new_cmd("echo two");
    s2.hold = true;
    s2.owner_session = Some("ses_b".to_owned());
    s2.notify_session_id = Some("ses_b".to_owned());
    let id2 = svc.enqueue("default".to_owned(), s2).await.expect("s2");

    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![id1.clone(), id2.clone()],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: true,
        })
        .await
        .expect("merge");

    // Suppress via source id follows Merged -> merged.id and keeps owner_session.
    let changed_before = events.changed.lock().expect("changed").len();
    let silent_before = events.silent.lock().expect("silent").len();
    svc.suppress_notification_for(&id1, "ses_a").await;
    assert!(svc.is_job_suppressed_for(&id1, "ses_a").await);
    assert!(svc.is_job_suppressed_for(&merged.id, "ses_a").await);
    assert!(!svc.is_job_suppressed_for(&merged.id, "ses_b").await);
    let live = svc.job(&merged.id).await.expect("merged");
    assert_eq!(live.owner_session.as_deref(), Some("ses_a"));
    assert_eq!(live.notify_session_id.as_deref(), Some("ses_b"));
    assert!(live.notify_on_finish);
    assert_eq!(
        events.changed.lock().expect("changed").len(),
        changed_before
    );
    assert_eq!(
        events.silent.lock().expect("silent").len(),
        silent_before + 1
    );

    // Run to terminal, then suppress remaining session and update metadata silently.
    svc.release(&merged.id).await.expect("release");
    let _ = svc
        .wait(&merged.id, Duration::from_secs(2))
        .await
        .expect("wait");
    let changed_terminal = events.changed.lock().expect("changed").len();
    let silent_terminal = events.silent.lock().expect("silent").len();

    svc.suppress_notification_for(&id2, "ses_b").await;
    let done = svc.job(&merged.id).await.expect("done");
    assert!(!done.notify_on_finish);
    assert_eq!(done.owner_session.as_deref(), Some("ses_a"));
    assert!(svc.is_job_suppressed_for(&merged.id, "ses_b").await);
    assert_eq!(
        events.changed.lock().expect("changed").len(),
        changed_terminal
    );
    assert_eq!(
        events.silent.lock().expect("silent").len(),
        silent_terminal + 1
    );

    svc.suppress_notification(&id1).await;
    assert_eq!(
        events.changed.lock().expect("changed").len(),
        changed_terminal
    );
    assert_eq!(
        events.silent.lock().expect("silent").len(),
        silent_terminal + 2
    );

    let _ = svc
        .set_metadata(&id1, json!({ "terminal": true }))
        .await
        .expect("set metadata");
    assert_eq!(
        events.changed.lock().expect("changed").len(),
        changed_terminal
    );
    assert_eq!(
        events.silent.lock().expect("silent").len(),
        silent_terminal + 3
    );
}

#[tokio::test]
async fn merge_rejects_scheduled_and_respects_quiet_sources() {
    let clock = TestClock::new(20_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let mut cfg = JobConfig::default().with_lane("default", 1);
    cfg.max_queue = 2;
    let svc = JobService::new(cfg, runner, events, clock);

    let scheduled_id = svc
        .enqueue(
            "default".to_owned(),
            NewJob {
                schedule: Some(JobScheduleSpec {
                    delay_ms: Some(5_000),
                    ..Default::default()
                }),
                ..new_cmd("echo sched")
            },
        )
        .await
        .expect("sched");
    let mut held = new_cmd("echo held");
    held.hold = true;
    let held_id = svc.enqueue("default".to_owned(), held).await.expect("held");
    let err = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![scheduled_id, held_id],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: true,
        })
        .await
        .expect_err("scheduled job must fail merge");
    assert!(err.to_string().contains("scheduled"), "{err}");

    let mut h1 = new_cmd("echo h1");
    h1.hold = true;
    h1.notify_on_finish = false;
    h1.owner_session = Some("ses_quiet".to_owned());
    h1.notify_session_id = Some("ses_quiet".to_owned());
    let h1_id = svc.enqueue("default".to_owned(), h1).await.expect("h1");

    let mut h2 = new_cmd("echo h2");
    h2.hold = true;
    h2.owner_session = Some("ses_loud".to_owned());
    h2.notify_session_id = Some("ses_loud".to_owned());
    let h2_id = svc.enqueue("default".to_owned(), h2).await.expect("h2");

    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![h1_id, h2_id],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: true,
        })
        .await
        .expect("merge quiet+loud");
    assert!(merged.notify_on_finish);
    assert_eq!(merged.notify_session_id.as_deref(), Some("ses_loud"));
    assert_eq!(merged.subscribers, vec!["ses_loud".to_owned()]);
    assert!(svc.is_job_suppressed_for(&merged.id, "ses_quiet").await);
    assert!(!svc.is_job_suppressed_for(&merged.id, "ses_loud").await);
    svc.suppress_notification_for(&merged.id, "ses_loud").await;
    assert!(!svc.job(&merged.id).await.expect("merged").notify_on_finish);
}

#[tokio::test]
async fn failed_merge_preserves_tokens_and_split_rollback_resets_dispatcher() {
    let gate = BarrierRunner::new();
    let mut gate_cfg = JobConfig::default().with_lane("default", 1);
    gate_cfg.max_queue = 1;
    let gate_svc = JobService::new(
        gate_cfg,
        gate.clone(),
        Arc::new(RecordingEvents::default()),
        TestClock::new(1_000),
    );
    let _running = gate_svc
        .enqueue("default".to_owned(), new_cmd("echo run"))
        .await
        .expect("running");
    gate.wait_active(1).await;
    let _queued = gate_svc
        .enqueue("default".to_owned(), new_cmd("echo occ"))
        .await
        .expect("occ");
    let mut a = new_cmd("echo a");
    a.hold = true;
    let a_id = gate_svc.enqueue("default".to_owned(), a).await.expect("a");
    let mut b = new_cmd("echo b");
    b.hold = true;
    let b_id = gate_svc.enqueue("default".to_owned(), b).await.expect("b");
    let err = gate_svc
        .merge_jobs(MergeRequest {
            job_ids: vec![a_id.clone(), b_id.clone()],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: false,
        })
        .await
        .expect_err("full queue must fail merge");
    assert!(matches!(err, JobError::QueueFull { .. }), "{err:?}");
    assert!(gate_svc.tokens().get(&a_id).is_some());
    assert!(gate_svc.tokens().get(&b_id).is_some());
    gate.release_n(2);

    let clock = TestClock::new(10_000);
    let blocker = BarrierRunner::new();
    let events = Arc::new(RecordingEvents::default());
    let mut cfg = JobConfig::default().with_lane("default", 1);
    cfg.max_queue = 1;
    let svc = JobService::new(cfg, blocker.clone(), events, clock);

    let blocker_id = svc
        .enqueue("default".to_owned(), new_cmd("echo block-default"))
        .await
        .expect("blocker");
    blocker.wait_active(1).await;

    let parent_id = svc
        .enqueue("default".to_owned(), new_cmd("echo split-me"))
        .await
        .expect("parent");
    // Both children classify onto brand-new `cargo:/repo`, so child[0] flips
    // `dispatcher_started = true` and child[1] fails with `QueueFull`.
    let err = svc
        .split_job(SplitRequest {
            job_id: parent_id.clone(),
            commands: vec!["cargo check".to_owned(), "cargo test".to_owned()],
            sequential: false,
            priority: None,
            reason: None,
        })
        .await
        .expect_err("second cargo child hits max_queue=1");
    assert!(matches!(err, JobError::QueueFull { .. }), "{err:?}");
    assert!(svc.tokens().get(&parent_id).is_some());
    blocker.release_n(3);
    let _ = svc.wait(&blocker_id, Duration::from_secs(2)).await;

    // Subsequent job on `cargo:/repo` must start cleanly (lane not wedged).
    let fresh_id = svc
        .enqueue("cargo:/repo".to_owned(), new_cmd("cargo fmt --check"))
        .await
        .expect("fresh");
    let done = svc
        .wait(&fresh_id, Duration::from_secs(2))
        .await
        .expect("lane must not wedge");
    assert!(matches!(done.state, JobState::Succeeded { exit: 0 }));
}

#[tokio::test]
async fn update_lanes_raises_and_lowers_concurrency_live() {
    let runner = BarrierRunner::new();
    let cfg = JobConfig::default().with_lane("default", 1);
    let svc = JobService::new(
        cfg,
        runner.clone(),
        Arc::new(RecordingEvents::default()),
        TestClock::new(1_000),
    );

    let mut ids = Vec::new();
    for i in 0..4 {
        ids.push(
            svc.enqueue("default".to_owned(), new_cmd(&format!("echo r{i}")))
                .await
                .expect("enqueue"),
        );
    }
    runner.wait_active(1).await;

    // Raise 1 -> 4: all three queued jobs must start while the first is still running.
    svc.update_lanes(HashMap::from([("default".to_owned(), 4)]))
        .await;
    runner.wait_active(4).await;
    assert_eq!(runner.peak.load(Ordering::SeqCst), 4);

    // Lower 4 -> 1 while 4 jobs are active, enqueue 2 more, and release the 4 active jobs.
    svc.update_lanes(HashMap::from([("default".to_owned(), 1)]))
        .await;
    let tail1 = svc
        .enqueue("default".to_owned(), new_cmd("echo t1"))
        .await
        .expect("t1");
    let tail2 = svc
        .enqueue("default".to_owned(), new_cmd("echo t2"))
        .await
        .expect("t2");
    runner.release_n(4);
    for id in ids {
        let done = svc.wait(&id, Duration::from_secs(2)).await.expect("done");
        assert!(matches!(done.state, JobState::Succeeded { exit: 0 }));
    }

    // Only one of tail1/tail2 may execute concurrently.
    runner.wait_active(1).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(runner.active.load(Ordering::SeqCst), 1);
    runner.release_n(1);
    runner.wait_active(1).await;
    runner.release_n(1);
    for id in [tail1, tail2] {
        let done = svc
            .wait(&id, Duration::from_secs(2))
            .await
            .expect("tail done");
        assert!(matches!(done.state, JobState::Succeeded { exit: 0 }));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finish_emits_changed_before_pruning_terminal_excess() {
    let clock = TestClock::new(50_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(QueueCheckEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events.clone(), clock);
    *events.service.lock().expect("svc") = Some(svc.clone());

    let mut last_id = String::new();
    for i in 0..205 {
        last_id = svc
            .enqueue("default".to_owned(), new_cmd(&format!("echo {i}")))
            .await
            .expect("enqueue");
        let _ = svc
            .wait(&last_id, Duration::from_secs(2))
            .await
            .expect("wait");
    }
    assert!(
        svc.job(&last_id).await.is_some(),
        "just-finished job must survive prune"
    );
    // `svc.wait()` wakes on `watch::send_replace` just before `events.changed()`
    // runs outside the state lock, so wait for the final callback to record.
    tokio::time::timeout(Duration::from_secs(2), async {
        while events.seen_before_prune.lock().expect("seen").len() < 205 {
            events.notify_changed.notified().await;
        }
    })
    .await
    .expect("all terminal changed events must arrive");
    let seen = events.seen_before_prune.lock().expect("seen");
    assert_eq!(seen.len(), 205);
    assert!(
        seen.iter().all(|(_, exists)| *exists),
        "every job must still be present when `changed` fires"
    );
}

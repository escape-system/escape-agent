use std::{sync::Arc, time::Duration};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobRunner, JobScheduleSpec, JobService, JobState, NewJob,
    RunnerResult,
};

use crate::support::{RecordingEvents, TestClock, new_cmd};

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

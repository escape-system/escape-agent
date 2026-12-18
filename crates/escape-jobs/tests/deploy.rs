//! `JobKind::Deploy` conveyor behavior: wire shape, dispatch through the
//! deploy runner hook, missing-runner failure, timer/dependency promotion,
//! restore, cancel, merge/split and coalescing exclusions.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use escape_jobs::{
    BoxFuture, DeployRunner, Job, JobConfig, JobEvents, JobKind, JobRecord, JobRunner,
    JobScheduleSpec, JobService, JobSource, JobState, MergeRequest, NewJob, RestoreError,
    RunnerResult, SplitRequest, SystemClock,
};
use serde_json::json;

#[derive(Default)]
struct RecordingEvents {
    changed: Mutex<Vec<(String, String, String)>>,
    persisted: Mutex<Vec<String>>,
}

impl JobEvents for RecordingEvents {
    fn changed(&self, job: &Job) {
        self.changed.lock().expect("changed").push((
            job.id.clone(),
            job.kind_label(),
            job.state.label().to_owned(),
        ));
    }

    fn persist_sync<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.persisted
            .lock()
            .expect("persisted")
            .push(format!("{}:{}", job.id, job.state.label()));
        Box::pin(async { Ok(()) })
    }
}

trait KindLabel {
    fn kind_label(&self) -> String;
}

impl KindLabel for Job {
    fn kind_label(&self) -> String {
        serde_json::to_value(self.kind)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default()
    }
}

#[derive(Default)]
struct DeployRecorder {
    calls: Mutex<Vec<String>>,
    fail: AtomicBool,
}

impl DeployRunner for DeployRecorder {
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.calls.lock().expect("calls").push(job.id.clone());
        let fail = self.fail.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                RunnerResult::failure(-1, "simulated deploy failure")
            } else {
                RunnerResult::success()
            }
        })
    }
}

struct GateDeployRunner {
    calls: AtomicUsize,
    releases: tokio::sync::Semaphore,
}

impl GateDeployRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            releases: tokio::sync::Semaphore::new(0),
        })
    }
    fn release(&self) {
        self.releases.add_permits(1);
    }
}

impl DeployRunner for GateDeployRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let _permit = self.releases.acquire().await.expect("release");
            RunnerResult::success()
        })
    }
}

struct GateCommandRunner {
    releases: tokio::sync::Semaphore,
    started: tokio::sync::Notify,
}

impl GateCommandRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            releases: tokio::sync::Semaphore::new(0),
            started: tokio::sync::Notify::new(),
        })
    }
    fn release(&self) {
        self.releases.add_permits(1);
    }
}

impl JobRunner for GateCommandRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.started.notify_one();
        Box::pin(async move {
            let _permit = self.releases.acquire().await.expect("release");
            RunnerResult::success()
        })
    }
}

#[derive(Default)]
struct OkRunner;

impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

struct MemorySource(Vec<JobRecord>);

impl JobSource for MemorySource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        let rows = self.0.clone();
        Box::pin(async move { Ok(rows) })
    }
}

fn deploy_new(service: &str) -> NewJob {
    NewJob {
        kind: JobKind::Deploy,
        command: format!("deploy {service}"),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: Some("ses_deploy".to_owned()),
        notify_session_id: Some("ses_deploy".to_owned()),
        notify_on_finish: true,
        prompt: None,
        reason: None,
        label: Some(format!("deploy {service}")),
        tree_rev: None,
        depends_on: Vec::new(),
        hold: false,
        schedule: None,
    }
}

fn command_new(command: &str) -> NewJob {
    NewJob {
        kind: JobKind::Command,
        command: command.to_owned(),
        cwd: PathBuf::from("/repo"),
        ..deploy_new("unused")
    }
}

async fn wait_terminal(jobs: &JobService, id: &str) -> Job {
    jobs.wait(id, Duration::from_secs(10))
        .await
        .expect("job terminal")
}

async fn wait_until<F: Fn() -> bool>(what: &str, check: F) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn deploy_kind_serializes_as_deploy() {
    assert_eq!(
        serde_json::to_value(JobKind::Deploy).unwrap(),
        json!("deploy")
    );
    let parsed: JobKind = serde_json::from_value(json!("deploy")).unwrap();
    assert_eq!(parsed, JobKind::Deploy);
}

#[tokio::test]
async fn deploy_dispatches_registered_runner_persists_and_notifies() {
    let events = Arc::new(RecordingEvents::default());
    let deploy = Arc::new(DeployRecorder::default());
    let jobs = JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        events.clone(),
        Arc::new(SystemClock),
    )
    .with_deploy_runner(deploy.clone());
    assert!(jobs.has_deploy_runner());
    let id = jobs
        .enqueue("deploy".to_owned(), deploy_new("api"))
        .await
        .expect("enqueue deploy");
    let job = wait_terminal(&jobs, &id).await;
    assert!(matches!(job.state, JobState::Succeeded { exit: 0 }));
    assert_eq!(job.kind, JobKind::Deploy);
    assert!(!job.notify_on_finish || job.notify_session_id.is_some());
    assert_eq!(
        deploy.calls.lock().unwrap().as_slice(),
        std::slice::from_ref(&id)
    );
    let changed = events.changed.lock().unwrap().clone();
    assert!(
        changed
            .iter()
            .any(|(jid, kind, state)| { jid == &id && kind == "deploy" && state == "running" })
    );
    assert!(
        changed
            .iter()
            .any(|(jid, _, state)| { jid == &id && state == "succeeded" })
    );
    assert!(
        events
            .persisted
            .lock()
            .unwrap()
            .iter()
            .any(|entry| entry == &format!("{id}:succeeded")),
        "terminal deploy state must persist synchronously"
    );
}

#[tokio::test]
async fn missing_deploy_runner_fails_job_with_structured_message() {
    let jobs = JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(RecordingEvents::default()),
        Arc::new(SystemClock),
    );
    let id = jobs
        .enqueue("deploy".to_owned(), deploy_new("api"))
        .await
        .expect("enqueue deploy");
    let job = wait_terminal(&jobs, &id).await;
    match job.state {
        JobState::Failed { message, .. } => {
            assert!(
                message.contains("deploy runner is not configured"),
                "{message}"
            );
            assert_eq!(job.kind, JobKind::Deploy);
        }
        other => panic!("expected failed deploy job, got {other:?}"),
    }
}

#[tokio::test]
async fn deploy_cancel_before_dispatch_and_held_state() {
    let deploy = GateDeployRunner::new();
    let service = Arc::new(
        JobService::new(
            JobConfig::default(),
            Arc::new(OkRunner),
            Arc::new(RecordingEvents::default()),
            Arc::new(SystemClock),
        )
        .with_deploy_runner(deploy.clone()),
    );
    let mut held = deploy_new("api");
    held.hold = true;
    let held_id = service
        .enqueue("deploy".to_owned(), held)
        .await
        .expect("enqueue held");
    let held_job = service.job(&held_id).await.expect("job");
    assert!(matches!(held_job.state, JobState::Held));
    assert!(service.cancel(&held_id).await.expect("cancel"));
    assert!(matches!(
        service.job(&held_id).await.unwrap().state,
        JobState::Cancelled
    ));
    assert_eq!(deploy.calls.load(Ordering::SeqCst), 0);
    let id = service
        .enqueue("deploy".to_owned(), deploy_new("api"))
        .await
        .expect("enqueue running");
    wait_until("deploy started", || {
        deploy.calls.load(Ordering::SeqCst) == 1
    })
    .await;
    deploy.release();
    let job = wait_terminal(&service, &id).await;
    assert!(matches!(job.state, JobState::Succeeded { .. }));
    assert!(!service.cancel(&id).await.unwrap());
}

#[tokio::test]
async fn deploy_timer_fires_and_dependency_promotes() {
    let deploy = Arc::new(DeployRecorder::default());
    let jobs = job_service_with(Arc::new(OkRunner), deploy.clone());
    let mut scheduled = deploy_new("timer");
    scheduled.schedule = Some(JobScheduleSpec {
        delay_ms: Some(5),
        ..JobScheduleSpec::default()
    });
    let scheduled_id = jobs.enqueue("deploy".to_owned(), scheduled).await.unwrap();
    assert_eq!(
        jobs.job(&scheduled_id).await.unwrap().state.label(),
        "scheduled"
    );
    let fired = wait_terminal(&jobs, &scheduled_id).await;
    assert!(matches!(fired.state, JobState::Succeeded { .. }));
    assert!(deploy.calls.lock().unwrap().contains(&scheduled_id));

    let command_gate = GateCommandRunner::new();
    let gate_jobs = job_service_with(command_gate.clone(), deploy.clone());
    let upstream = gate_jobs
        .enqueue("default".to_owned(), command_new("sleep build"))
        .await
        .unwrap();
    command_gate.started.notified().await;
    let mut dependent = deploy_new("dependent");
    dependent.depends_on = vec![upstream.clone()];
    let dependent_id = gate_jobs
        .enqueue("deploy".to_owned(), dependent)
        .await
        .unwrap();
    assert_eq!(
        gate_jobs.job(&dependent_id).await.unwrap().state.label(),
        "waiting_dep"
    );
    command_gate.release();
    let done = wait_terminal(&gate_jobs, &dependent_id).await;
    assert!(matches!(done.state, JobState::Succeeded { .. }));
    assert!(deploy.calls.lock().unwrap().contains(&dependent_id));
}

fn job_service_with(runner: Arc<dyn JobRunner>, deploy: Arc<dyn DeployRunner>) -> JobService {
    JobService::new(
        JobConfig::default(),
        runner,
        Arc::new(RecordingEvents::default()),
        Arc::new(SystemClock),
    )
    .with_deploy_runner(deploy)
}

#[tokio::test]
async fn deploy_jobs_never_merge_split_or_coalesce() {
    let deploy = GateDeployRunner::new();
    let service = Arc::new(job_service_with(Arc::new(OkRunner), deploy.clone()));
    let mut first = deploy_new("api");
    first.tree_rev = Some("rev1".to_owned());
    let mut second = deploy_new("api");
    second.tree_rev = Some("rev1".to_owned());
    let first_id = service.enqueue("deploy".to_owned(), first).await.unwrap();
    let second_res = service
        .enqueue_detailed("deploy".to_owned(), second)
        .await
        .unwrap();
    assert!(!second_res.subscribed);
    assert_ne!(first_id, second_res.id);
    wait_until("first deploy starts", || {
        deploy.calls.load(Ordering::SeqCst) == 1
    })
    .await;
    // Built-in `deploy` lane serializes deploys (`concurrency = 1`), so the second
    // deploy remains queued until the first finishes instead of racing the live target.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(deploy.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        service.job(&second_res.id).await.unwrap().state,
        JobState::Queued
    ));
    let merged = service
        .merge_jobs(MergeRequest {
            job_ids: vec![first_id.clone(), second_res.id.clone()],
            command: Some("echo merged".to_owned()),
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: false,
        })
        .await
        .expect_err("deploy jobs cannot merge");
    assert!(merged.to_string().contains("not a command job"), "{merged}");
    let split = service
        .split_job(SplitRequest {
            job_id: first_id.clone(),
            commands: vec!["echo a".to_owned(), "echo b".to_owned()],
            sequential: false,
            priority: None,
            reason: None,
        })
        .await
        .expect_err("deploy jobs cannot split");
    assert!(split.to_string().contains("not a command job"), "{split}");
    deploy.release();
    let _ = wait_terminal(&service, &first_id).await;
    wait_until("second deploy starts after first finishes", || {
        deploy.calls.load(Ordering::SeqCst) == 2
    })
    .await;
    deploy.release();
    let _ = wait_terminal(&service, &second_res.id).await;

    let command_gate = GateCommandRunner::new();
    let cmd_service = Arc::new(job_service_with(
        command_gate.clone(),
        Arc::new(DeployRecorder::default()),
    ));
    let mut cmd1 = command_new("echo same");
    cmd1.tree_rev = Some("rev1".to_owned());
    let mut cmd2 = command_new("echo same");
    cmd2.tree_rev = Some("rev1".to_owned());
    let c1 = cmd_service
        .enqueue("default".to_owned(), cmd1)
        .await
        .unwrap();
    let c2 = cmd_service
        .enqueue_detailed("default".to_owned(), cmd2)
        .await
        .unwrap();
    assert!(c2.subscribed);
    assert_eq!(c1, c2.id);
    command_gate.release();
    let _ = wait_terminal(&cmd_service, &c1).await;
}

#[tokio::test]
async fn restore_preserves_deploy_kind_and_fails_interrupted_running() {
    let mut held = held_record("job_10", JobKind::Deploy, JobState::Held);
    held.metadata = Some(json!({"deploy": {"serviceID": "api"}}));
    let running = JobRecord {
        id: "job_11".to_owned(),
        state: JobState::Running,
        queued_ms: 20,
        started_ms: Some(30),
        ..held_record("job_11", JobKind::Deploy, JobState::Running)
    };
    let service = JobService::restore(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(RecordingEvents::default()),
        Arc::new(SystemClock),
        Arc::new(MemorySource(vec![held, running])),
    )
    .await
    .expect("restore");
    let held_job = service.job("job_10").await.expect("held restored");
    assert_eq!(held_job.kind, JobKind::Deploy);
    assert!(matches!(held_job.state, JobState::Held));
    let running_job = service.job("job_11").await.expect("running restored");
    match running_job.state {
        JobState::Failed { message, .. } => assert!(message.contains("interrupted"), "{message}"),
        other => panic!("expected failed running deploy, got {other:?}"),
    }
    service.shutdown().await;
}

fn held_record(id: &str, kind: JobKind, state: JobState) -> JobRecord {
    JobRecord {
        id: id.to_owned(),
        kind,
        lane: "deploy".to_owned(),
        command: "deploy api".to_owned(),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: Some("ses_deploy".to_owned()),
        notify_session_id: Some("ses_deploy".to_owned()),
        notify_on_finish: true,
        prompt: None,
        reason: None,
        label: None,
        state,
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: 10,
        started_ms: None,
        finished_ms: None,
        output_path: None,
        subscribers: Vec::new(),
        metadata: None,
    }
}

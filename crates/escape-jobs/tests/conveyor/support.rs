use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
};

use escape_jobs::{
    BoxFuture, Clock, Job, JobEvents, JobKind, JobRecord, JobRunner, JobSource, JobState, NewJob,
    RestartHook, RestoreError, RunnerResult,
};

#[derive(Debug)]
pub(crate) struct TestClock(AtomicI64);

impl TestClock {
    pub(crate) fn new(now: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(now)))
    }

    pub(crate) fn advance(&self, ms: i64) {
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
pub(crate) struct RecordingEvents {
    pub(crate) changed: StdMutex<Vec<Job>>,
    pub(crate) silent: StdMutex<Vec<Job>>,
    pub(crate) prompts: StdMutex<Vec<(String, String, u32)>>,
    pub(crate) sync_persisted: StdMutex<Vec<String>>,
    pub(crate) order: StdMutex<Vec<String>>,
    pub(crate) fail_persist_sync: AtomicBool,
}

impl JobEvents for RecordingEvents {
    fn changed(&self, job: &Job) {
        self.changed.lock().expect("changed").push(job.clone());
        self.order
            .lock()
            .expect("order")
            .push(format!("changed:{}:{}", job.id, job.state.label()));
    }

    fn persist_sync<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.sync_persisted
            .lock()
            .expect("sync")
            .push(format!("{}:{}", job.id, job.state.label()));
        self.order.lock().expect("order").push(format!(
            "persist_sync:{}:{}",
            job.id,
            job.state.label()
        ));
        let fail = self.fail_persist_sync.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                Err("simulated sync persistence failure".to_owned())
            } else {
                Ok(())
            }
        })
    }

    fn prompt_due(&self, job: &Job, run_number: u32, _due_ms: i64) {
        self.prompts.lock().expect("prompts").push((
            job.id.clone(),
            job.prompt.clone().unwrap_or_default(),
            run_number,
        ));
        self.order
            .lock()
            .expect("order")
            .push(format!("prompt_due:{}:{run_number}", job.id));
    }

    fn updated_silent(&self, job: &Job) {
        self.silent.lock().expect("silent").push(job.clone());
        self.order.lock().expect("order").push(format!(
            "updated_silent:{}:{}",
            job.id,
            job.state.label()
        ));
    }
}

#[derive(Debug, Default)]
pub(crate) struct RecordingRunner {
    pub(crate) executed: StdMutex<Vec<String>>,
    pub(crate) fail_matching: StdMutex<Option<String>>,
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
pub(crate) struct TestRestartHook {
    triggered: StdMutex<Vec<String>>,
    pub(crate) called: AtomicBool,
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

pub(crate) struct MemorySource(pub(crate) Vec<JobRecord>);

impl JobSource for MemorySource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        let rows = self.0.clone();
        Box::pin(async move { Ok(rows) })
    }
}

pub(crate) fn new_cmd(cmd: &str) -> NewJob {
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

pub(crate) fn legacy_ticket_record() -> JobRecord {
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

//! Shared fixtures for async verification recipe/pipeline tests: controllable
//! job runners, store-persisting `JobEvents`, a store-backed `JobSource` and
//! polling helpers.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRecord, JobRunner, JobService, JobSource, JobState,
    RestoreError, RunnerResult, SystemClock,
};
use escape_store::Store;
use escape_types::{RecipeScope, VerificationRecipe};
use serde_json::json;
use tokio::sync::Semaphore;

use crate::support::{EVENT_WAIT, POLL};

pub(crate) fn recipe(id: &str, command: &str) -> VerificationRecipe {
    VerificationRecipe {
        id: id.to_owned(),
        command: command.to_owned(),
        cwd: None,
        scope: RecipeScope::Root,
        timeout_ms: None,
        env: None,
        r#async: true,
        services: None,
    }
}

pub(crate) fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

pub(crate) fn manifest_for(recipe_id: &str, command: &str) -> String {
    json!({
        "version": 1,
        "repos": [{
            "id": "escape",
            "root": ".",
            "verification": [{ "id": recipe_id, "command": command, "scope": "root" }]
        }]
    })
    .to_string()
}

#[derive(Default)]
pub(crate) struct StoreEvents {
    store: Option<Arc<Store>>,
    pub(crate) changed: Mutex<Vec<Job>>,
}

impl StoreEvents {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self {
            store: Some(store),
            changed: Mutex::new(Vec::new()),
        }
    }
}

impl JobEvents for StoreEvents {
    fn changed(&self, job: &Job) {
        self.changed.lock().expect("changed").push(job.clone());
        if let Some(store) = self.store.clone()
            && let Ok(value) = serde_json::to_value(job)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = store.save_job(&value).await;
            });
        }
    }
}

pub(crate) struct OkRunner;

impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

pub(crate) struct FailRunner {
    pub(crate) exit: i32,
    pub(crate) message: String,
}

impl JobRunner for FailRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        let result = RunnerResult::failure(self.exit, self.message.clone());
        Box::pin(async move { result })
    }
}

pub(crate) struct GatedRunner {
    pub(crate) permits: Arc<Semaphore>,
    pub(crate) result: RunnerResult,
}

impl JobRunner for GatedRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        let permits = Arc::clone(&self.permits);
        let result = self.result.clone();
        Box::pin(async move {
            let permit = permits.acquire().await.expect("semaphore open");
            permit.forget();
            result
        })
    }
}

pub(crate) struct HangingRunner;

impl JobRunner for HangingRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(std::future::pending())
    }
}

pub(crate) fn service_with_runner(
    store: Arc<Store>,
    runner: Arc<dyn JobRunner>,
) -> Arc<JobService> {
    Arc::new(JobService::new(
        JobConfig::default(),
        runner,
        Arc::new(StoreEvents::new(store)),
        Arc::new(SystemClock),
    ))
}

pub(crate) struct StoreJobSource {
    pub(crate) store: Arc<Store>,
}

impl JobSource for StoreJobSource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        Box::pin(async move {
            let rows = self
                .store
                .jobs_all()
                .await
                .map_err(|error| RestoreError::Source(error.to_string()))?;
            rows.iter()
                .map(|row| {
                    serde_json::from_value(row.clone())
                        .map_err(|error| RestoreError::Source(error.to_string()))
                })
                .collect()
        })
    }
}

pub(crate) async fn restored_service(
    store: Arc<Store>,
    runner: Arc<dyn JobRunner>,
) -> Arc<JobService> {
    let events = Arc::new(StoreEvents::new(Arc::clone(&store)));
    Arc::new(
        JobService::restore(
            JobConfig::default(),
            runner,
            events,
            Arc::new(SystemClock),
            Arc::new(StoreJobSource { store }),
        )
        .await
        .expect("restore job service"),
    )
}

pub(crate) async fn wait_until<F, Fut>(label: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        if check().await {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(POLL).await;
    }
}

pub(crate) fn assert_job_terminal(job: &Job) -> &'static str {
    match job.state {
        JobState::Succeeded { .. } => "succeeded",
        JobState::Failed { .. } => "failed",
        JobState::Cancelled => "cancelled",
        _ => panic!("job is not terminal: {:?}", job.state),
    }
}

pub(crate) async fn wait_row<F>(
    harness: &crate::support::Harness,
    repo: &str,
    hash: &str,
    label: &str,
    mut check: F,
) -> escape_store::VerificationRecordRow
where
    F: FnMut(&escape_store::VerificationRecordRow) -> bool,
{
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let rows = harness
            .store
            .list_verifications(Some(repo), Some(hash), None, 20)
            .await
            .unwrap_or_default();
        if let Some(row) = rows.into_iter().find(|row| check(row)) {
            return row;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(POLL).await;
    }
}

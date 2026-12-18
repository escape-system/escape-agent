//! Job metadata attachment and lifecycle watch/subscription APIs
//! (`docs/34-mission-runtime.md` §5.3.2).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRecord, JobRunner, JobService, JobSource, JobState,
    MergeRequest, NewJob, RestoreError, RunnerResult, SystemClock,
};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

struct CaptureEvents {
    changed: Mutex<Vec<Job>>,
}

impl Default for CaptureEvents {
    fn default() -> Self {
        Self {
            changed: Mutex::new(Vec::new()),
        }
    }
}

impl JobEvents for CaptureEvents {
    fn changed(&self, job: &Job) {
        self.changed.lock().expect("changed").push(job.clone());
    }
}

struct GatedRunner {
    permits: Arc<Semaphore>,
    fail: bool,
}

impl JobRunner for GatedRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        let permits = Arc::clone(&self.permits);
        let fail = self.fail;
        Box::pin(async move {
            let permit = permits.acquire().await.expect("semaphore open");
            permit.forget();
            if fail {
                RunnerResult::failure(3, "verification failed")
            } else {
                RunnerResult::success()
            }
        })
    }
}

struct LocalSource(Vec<JobRecord>);

impl JobSource for LocalSource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        let rows = self.0.clone();
        Box::pin(async move { Ok(rows) })
    }
}

struct OkRunner;

impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

fn command_job(command: &str) -> NewJob {
    NewJob {
        kind: escape_jobs::JobKind::Command,
        command: command.to_owned(),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: Some("ses_1".to_owned()),
        notify_session_id: Some("ses_1".to_owned()),
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        tree_rev: None,
        depends_on: Vec::new(),
        hold: false,
        schedule: None,
    }
}

fn gated_service(permits: Arc<Semaphore>, events: Arc<CaptureEvents>) -> Arc<JobService> {
    Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(GatedRunner {
            permits,
            fail: false,
        }),
        events,
        Arc::new(SystemClock),
    ))
}

async fn wait_state(watch: &mut escape_jobs::JobWatch, target: JobState) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if watch.current().state == target {
                return;
            }
            assert!(
                watch.changed().await.is_some(),
                "watch closed waiting for {target:?}"
            );
        }
    })
    .await
    .expect("timed out waiting for job state");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn metadata_attach_watch_and_restore() {
    let permits = Arc::new(Semaphore::new(0));
    let events = Arc::new(CaptureEvents::default());
    let service = gated_service(Arc::clone(&permits), Arc::clone(&events));

    let mut new = command_job("echo verify");
    new.label = Some("verify:verify-unit".to_owned());
    new.notify_on_finish = false;
    let metadata = json!({
        "verification": {
            "repoRoot": "/repo",
            "snapshotHash": "sha256:abc",
            "scope": "root",
            "recipeID": "verify-unit"
        }
    });
    let queued = service
        .enqueue_with_metadata("default".to_owned(), new, metadata)
        .await
        .expect("enqueue with metadata");
    assert!(!queued.subscribed);
    let snapshot = service.job(&queued.id).await.expect("job exists");
    assert_eq!(
        snapshot.metadata.as_ref().unwrap()["verification"]["recipeID"],
        "verify-unit"
    );
    assert_eq!(snapshot.label.as_deref(), Some("verify:verify-unit"));
    assert!(!snapshot.notify_on_finish);
    assert!(
        events
            .changed
            .lock()
            .expect("changed")
            .iter()
            .any(|job| job.id == queued.id
                && job
                    .metadata
                    .as_ref()
                    .is_some_and(|meta| meta["verification"].is_object())),
        "enqueue change event carries metadata"
    );

    let mut watch = service.watch(&queued.id).await.expect("watch");
    assert_eq!(watch.current().id, queued.id);
    wait_state(&mut watch, JobState::Running).await;

    let updated = service
        .set_metadata(
            &queued.id,
            json!({"verification": {"recipeID": "verify-unit"}, "extra": 1}),
        )
        .await
        .expect("set metadata");
    assert_eq!(updated.metadata.as_ref().unwrap()["extra"], 1);
    assert!(
        events
            .changed
            .lock()
            .expect("changed")
            .iter()
            .any(|job| job.id == queued.id
                && job.metadata.as_ref().is_some_and(|meta| meta["extra"] == 1)),
        "set_metadata emits changed with the new snapshot"
    );

    permits.add_permits(1);
    let terminal = wait_for_terminal(&mut watch).await;
    assert_eq!(terminal.id, queued.id);
    assert!(
        matches!(terminal.state, JobState::Succeeded { exit: 0 }),
        "{terminal:?}"
    );
    assert_eq!(watch.current().metadata.as_ref().unwrap()["extra"], 1);

    // Metadata survives persistence/restore.
    let mut held = command_job("echo held");
    held.hold = true;
    let queued_held = service
        .enqueue_with_metadata(
            "default".to_owned(),
            held,
            json!({"verification": {"recipeID": "held-check"}}),
        )
        .await
        .expect("enqueue held");
    let held_job = service.job(&queued_held.id).await.expect("held job");
    let record: JobRecord =
        serde_json::from_value(serde_json::to_value(&held_job).expect("job json"))
            .expect("job record");
    let restored: JobRecord = record;
    assert_eq!(
        restored.metadata.as_ref().unwrap()["verification"]["recipeID"],
        "held-check"
    );
    let restored_service = JobService::restore(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(CaptureEvents::default()),
        Arc::new(SystemClock),
        Arc::new(LocalSource(vec![restored])),
    )
    .await
    .expect("restore");
    let restored_job = restored_service
        .job(&queued_held.id)
        .await
        .expect("restored");
    assert_eq!(
        restored_job.metadata.as_ref().unwrap()["verification"]["recipeID"],
        "held-check"
    );
}

#[tokio::test]
async fn watch_follows_merged_target_and_metadata_follows_target() {
    let permits = Arc::new(Semaphore::new(0));
    let events = Arc::new(CaptureEvents::default());
    let service = gated_service(Arc::clone(&permits), Arc::clone(&events));

    let mut first = command_job("echo one");
    first.hold = true;
    let a = service
        .enqueue_detailed("default".to_owned(), first)
        .await
        .expect("enqueue a")
        .id;
    let mut second = command_job("echo two");
    second.hold = true;
    let b = service
        .enqueue_detailed("default".to_owned(), second)
        .await
        .expect("enqueue b")
        .id;

    let mut watch = service.watch(&a).await.expect("watch a");
    assert_eq!(watch.current().id, a);
    assert_eq!(watch.current().state, JobState::Held);

    let target = service
        .merge_jobs(MergeRequest {
            job_ids: vec![a.clone(), b],
            command: Some("echo merged".to_owned()),
            separator: None,
            priority: None,
            owner_session: None,
            label: Some("merged".to_owned()),
            hold: false,
        })
        .await
        .expect("merge jobs");
    assert_ne!(target.id, a);

    let followed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if watch.current().id == target.id {
                return watch.current().clone();
            }
            let Some(job) = watch.changed().await else {
                panic!("watch channel closed before following merge target");
            };
            if job.id == target.id {
                return job;
            }
        }
    })
    .await
    .expect("watch follows merged target");
    assert_eq!(followed.id, target.id);

    let attached = service
        .set_metadata(&a, json!({"verification": {"recipeID": "merged-check"}}))
        .await
        .expect("metadata follows merged target");
    assert_eq!(attached.id, target.id);
    assert_eq!(
        attached.metadata.as_ref().unwrap()["verification"]["recipeID"],
        "merged-check"
    );

    permits.add_permits(1);
    let terminal = wait_for_terminal(&mut watch).await;
    assert_eq!(terminal.id, target.id);
    assert!(
        matches!(terminal.state, JobState::Succeeded { exit: 0 }),
        "{terminal:?}"
    );
}

async fn wait_for_terminal(watch: &mut escape_jobs::JobWatch) -> Job {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if watch.current().state.is_terminal() {
            return watch.current().clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for terminal job"
        );
        let changed = tokio::time::timeout(Duration::from_millis(50), watch.changed()).await;
        match changed {
            Ok(Some(job)) => {
                if job.state.is_terminal() {
                    return job;
                }
            }
            Ok(None) => return watch.current().clone(),
            Err(_) => {}
        }
    }
}

#[test]
fn metadata_value_is_opaque() {
    let value: Value = json!({"verification": {"scope": "paths", "paths": ["crates/**"]}});
    assert_eq!(value["verification"]["paths"][0], "crates/**");
}

//! Workspace budget preflight: disk/RAM refusal, heavy/cargo concurrency caps,
//! structured `JobError::BudgetExceeded`, and no job enqueued on refusal.

use std::path::Path;
use std::sync::Arc;

use escape_config::WorkspaceBudgets;
use escape_jobs::{
    GIB_BYTES, Job, JobConfig, JobError, JobEvents, JobKind, JobRunner, JobService, JobState,
    MIB_BYTES, ResourceAvailability, ResourceProbe, RunnerResult, SystemClock,
};
use futures_util::future::BoxFuture;

struct FixedProbe {
    disk: Option<u64>,
    ram: Option<u64>,
}

impl ResourceProbe for FixedProbe {
    fn probe(&self, _path: &Path) -> ResourceAvailability {
        ResourceAvailability {
            disk_free_bytes: self.disk,
            ram_available_bytes: self.ram,
        }
    }
}

struct HangingRunner;

impl JobRunner for HangingRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(std::future::pending())
    }
}

struct NoopEvents;

impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

fn service(budgets: WorkspaceBudgets, probe: Arc<dyn ResourceProbe>) -> JobService {
    JobService::new(
        JobConfig::default(),
        Arc::new(HangingRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    )
    .with_budgets(budgets)
    .with_resource_probe(probe)
}

fn new_job(command: &str) -> escape_jobs::NewJob {
    escape_jobs::NewJob {
        kind: JobKind::Command,
        command: command.to_owned(),
        cwd: std::path::PathBuf::from("/repo"),
        priority: 0,
        owner_session: None,
        notify_session_id: None,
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

#[tokio::test]
async fn low_disk_and_ram_refuse_before_enqueue() {
    let budgets = WorkspaceBudgets {
        disk_min_free_gb: Some(2),
        ram_min_free_mb: Some(512),
        ..WorkspaceBudgets::default()
    };
    let jobs = service(
        budgets.clone(),
        Arc::new(FixedProbe {
            disk: Some(GIB_BYTES),
            ram: Some(GIB_BYTES),
        }),
    );
    let err = jobs
        .enqueue("cargo:/repo".to_owned(), new_job("cargo test"))
        .await
        .expect_err("low disk must refuse");
    assert_eq!(
        err,
        JobError::BudgetExceeded {
            resource: "disk".to_owned(),
            required: 2 * GIB_BYTES,
            available: GIB_BYTES,
        }
    );
    assert!(
        jobs.jobs(None, true).await.is_empty(),
        "refusal enqueues nothing"
    );

    jobs.set_resource_probe(Arc::new(FixedProbe {
        disk: Some(8 * GIB_BYTES),
        ram: Some(100 * MIB_BYTES),
    }));
    let err = jobs
        .enqueue("heavy".to_owned(), new_job("make"))
        .await
        .expect_err("low ram must refuse");
    assert_eq!(
        err,
        JobError::BudgetExceeded {
            resource: "ram".to_owned(),
            required: 512 * MIB_BYTES,
            available: 100 * MIB_BYTES,
        }
    );
    assert!(jobs.jobs(None, true).await.is_empty());

    // Unknown samples skip the resource check (probe errors are not refusals).
    jobs.set_resource_probe(Arc::new(FixedProbe {
        disk: None,
        ram: None,
    }));
    let id = jobs
        .enqueue("cargo:/repo".to_owned(), new_job("cargo test"))
        .await
        .expect("unknown probe sample allows");
    assert_eq!(jobs.jobs(None, true).await.len(), 1);
    assert!(jobs.job(&id).await.is_some());
}

#[tokio::test]
async fn heavy_and_cargo_caps_count_queued_and_running_jobs() {
    let budgets = WorkspaceBudgets {
        max_parallel_heavy_jobs: Some(2),
        max_parallel_cargo_targets: Some(1),
        ..WorkspaceBudgets::default()
    };
    let jobs = service(
        budgets,
        Arc::new(FixedProbe {
            disk: Some(10 * GIB_BYTES),
            ram: Some(10 * GIB_BYTES),
        }),
    );
    assert_eq!(jobs.target_dir(), None);
    let first = jobs
        .enqueue("cargo:/repo_a".to_owned(), new_job("cargo build --bin a"))
        .await
        .expect("first cargo job allowed");
    let first_state = jobs.job(&first).await.expect("first job").state;
    assert!(
        matches!(first_state, JobState::Queued | JobState::Running),
        "{first_state:?}"
    );

    let err = jobs
        .enqueue("cargo:/repo_b".to_owned(), new_job("cargo build --bin b"))
        .await
        .expect_err("cargo target cap reached");
    assert_eq!(
        err,
        JobError::BudgetExceeded {
            resource: "maxParallelCargoTargets".to_owned(),
            required: 2,
            available: 1,
        }
    );
    assert_eq!(jobs.jobs(None, true).await.len(), 1);

    let second = jobs
        .enqueue("heavy".to_owned(), new_job("make heavy"))
        .await
        .expect("heavy cap allows a second heavy job");
    assert_eq!(jobs.jobs(None, true).await.len(), 2);
    assert!(matches!(
        jobs.job(&second).await.expect("heavy job").state,
        JobState::Queued | JobState::Running
    ));
    let err = jobs
        .enqueue("heavy".to_owned(), new_job("make heavy again"))
        .await
        .expect_err("heavy cap reached");
    assert_eq!(
        err,
        JobError::BudgetExceeded {
            resource: "maxParallelHeavyJobs".to_owned(),
            required: 3,
            available: 2,
        }
    );
    assert_eq!(jobs.jobs(None, true).await.len(), 2);
}

#[tokio::test]
async fn preflight_method_checks_resources_for_deploy_style_jobs_and_target_dir() {
    let budgets = WorkspaceBudgets {
        disk_min_free_gb: Some(5),
        target_dir: Some("/tmp/escape-target".to_owned()),
        ..WorkspaceBudgets::default()
    };
    let jobs = service(
        budgets.clone(),
        Arc::new(FixedProbe {
            disk: Some(GIB_BYTES),
            ram: Some(GIB_BYTES),
        }),
    );
    assert_eq!(jobs.target_dir().as_deref(), Some("/tmp/escape-target"));
    assert_eq!(
        jobs.active_target_dirs(),
        vec!["/tmp/escape-target".to_owned()]
    );
    // Non-Command kinds (such as D2 deploy) are resource-checked even on a
    // non-heavy lane.
    let err = jobs
        .preflight_budgets("deploy", JobKind::Restart)
        .await
        .expect_err("deploy-style preflight checks disk");
    assert_eq!(
        err,
        JobError::BudgetExceeded {
            resource: "disk".to_owned(),
            required: 5 * GIB_BYTES,
            available: GIB_BYTES,
        }
    );
    // Command jobs on non-heavy lanes are not preflighted.
    jobs.preflight_budgets("default", JobKind::Command)
        .await
        .expect("default lane skips resource budgets");
    jobs.set_budgets(WorkspaceBudgets::default());
    jobs.preflight_budgets("deploy", JobKind::Restart)
        .await
        .expect("no budgets configured allows");
}

//! Safe deploy executor (`JobKind::Deploy`): staged artifact copy/build,
//! atomic same-filesystem swap with backup/rollback, optional restart hooks,
//! health gate, post-deploy verification and boot crash recovery
//! (`docs/34-mission-runtime.md` §6.2).

mod actions;
mod copy;
mod engine;
mod events;
mod health;
mod live;
mod paths;
mod plan;
mod process;
mod recover;
mod resolve;
mod setup;
mod stage;
mod swap;
mod verify;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use escape_jobs::{DeployRunner, Job, ResourceProbe, RunnerResult, SystemResourceProbe};
use escape_store::Store;

use crate::runtime::EventSink;

pub use escape_types::DeployPhase;
pub use plan::{
    DeployPlan, DeployPlanError, DeployRequest, is_database_path, request_from_job,
    resolve_deploy_plan, session_for_job, validate_version,
};
pub use recover::{mark_deploy_run, recover_deploy_runs};
pub use setup::ensure_deploy_executor;

/// Real `JobKind::Deploy` executor backed by durable `deploy_run` rows.
#[derive(Clone)]
pub struct DeployExecutor {
    pub(super) store: Arc<Store>,
    pub(super) sink: Option<Arc<dyn EventSink>>,
    pub(super) probe: Arc<dyn ResourceProbe>,
    pub(super) fail_rollback: Arc<AtomicBool>,
}

impl std::fmt::Debug for DeployExecutor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeployExecutor")
            .field("has_sink", &self.sink.is_some())
            .finish_non_exhaustive()
    }
}

impl DeployExecutor {
    /// Builds an executor that persists phases and publishes ephemeral events
    /// to `sink` (plus ledger `deploy.phase` rows when a mission exists).
    #[must_use]
    pub fn new(store: Arc<Store>, sink: Arc<dyn EventSink>) -> Self {
        Self {
            store,
            sink: Some(sink),
            probe: Arc::new(SystemResourceProbe),
            fail_rollback: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Builds an executor without an SSE sink (ledger + rows still persisted).
    #[must_use]
    pub fn without_sink(store: Arc<Store>) -> Self {
        Self {
            store,
            sink: None,
            probe: Arc::new(SystemResourceProbe),
            fail_rollback: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Overrides the resource probe used for the pending budget re-check.
    #[must_use]
    pub fn with_resource_probe(mut self, probe: Arc<dyn ResourceProbe>) -> Self {
        self.probe = probe;
        self
    }

    /// Fault-injection seam: forces filesystem rollback restoration to fail so
    /// the critical `rollback_failed` path can be exercised deterministically.
    #[must_use]
    pub fn with_rollback_failure(self, fail: bool) -> Self {
        self.fail_rollback
            .store(fail, std::sync::atomic::Ordering::SeqCst);
        self
    }

    pub(super) fn sink(&self) -> Option<&dyn EventSink> {
        self.sink.as_deref()
    }
}

impl DeployRunner for DeployExecutor {
    fn run<'a>(&'a self, job: &'a Job) -> escape_jobs::BoxFuture<'a, RunnerResult> {
        Box::pin(async move {
            self.run_inner(job, tokio_util::sync::CancellationToken::new())
                .await
        })
    }

    fn run_cancellable<'a>(
        &'a self,
        job: &'a Job,
        cancel: tokio_util::sync::CancellationToken,
    ) -> escape_jobs::BoxFuture<'a, RunnerResult> {
        Box::pin(async move { self.run_inner(job, cancel).await })
    }
}

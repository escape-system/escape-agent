//! Host-supplied boundaries for the `escape-jobs` conveyor service.

use std::future::Future;
use std::pin::Pin;

use crate::error::RestoreError;
use crate::types::{Job, JobRecord, RunnerResult};

/// A boxed async future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Source of persisted jobs for [`crate::JobService::restore`].
pub trait JobSource: Send + Sync {
    /// Loads every persisted job record.
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>>;
}

/// Executes one command job.
pub trait JobRunner: Send + Sync {
    /// Runs the command. A non-zero [`RunnerResult::exit`] marks the job failed.
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult>;
}

/// Executes one safe deploy job (`JobKind::Deploy`).
pub trait DeployRunner: Send + Sync {
    /// Runs the staged deploy and persists its phase transitions.
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult>;

    /// Cancellable variant used by the dispatcher; defaults to [`Self::run`].
    fn run_cancellable<'a>(
        &'a self,
        job: &'a Job,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'a, RunnerResult> {
        self.run(job)
    }
}

/// Receives conveyor lifecycle changes, prompt fires, and sync persistence flushes.
pub trait JobEvents: Send + Sync {
    /// Called without the service lock whenever a job changes state or priority.
    fn changed(&self, job: &Job);

    /// Synchronously persists a critical job state (e.g. `pending_restart`) before
    /// returning to callers or initiating process shutdown.
    fn persist_sync<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// Delivered when a `JobKind::Prompt` job fires (timer, cron, or dependency).
    fn prompt_due(&self, _job: &Job, _run_number: u32, _due_ms: i64) {}

    /// Persists an updated job snapshot silently without emitting SSE lifecycle
    /// events or spawning completion notifications (e.g. when suppressing
    /// notifications or updating metadata on an already-terminal job).
    fn updated_silent(&self, _job: &Job) {}
}

/// Triggers graceful server restart after a `PendingRestart` checkpoint has persisted.
pub trait RestartHook: Send + Sync + std::fmt::Debug {
    /// Signals the host process to gracefully stop and respawn cleanly.
    fn request_restart<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>>;
}

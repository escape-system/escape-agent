//! Errors returned by the job conveyor service and boot restore.

/// A conveyor or scheduler operation that could not be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    /// The lane's queue is full.
    #[error("lane `{lane}` queue is full (max {max})")]
    QueueFull {
        /// Lane name.
        lane: String,
        /// Configured maximum queue length.
        max: usize,
    },
    /// No job with this id exists.
    #[error("unknown job `{0}`")]
    UnknownJob(String),
    /// Only queued/held/scheduled jobs can be reordered.
    #[error("job `{id}` is not queued and cannot be reordered")]
    NotQueued {
        /// Job id.
        id: String,
    },
    /// Operation is invalid in the job's current state.
    #[error("cannot {action} job `{id}` in state `{state}`")]
    InvalidState {
        /// Job id.
        id: String,
        /// Attempted action.
        action: String,
        /// Current state label.
        state: String,
    },
    /// Two or more jobs could not be merged.
    #[error("cannot merge jobs: {0}")]
    MergeInvalid(String),
    /// A job could not be split.
    #[error("cannot split job: {0}")]
    SplitInvalid(String),
    /// Invalid schedule/timer parameters.
    #[error("invalid schedule: {0}")]
    InvalidSchedule(String),
    /// Self-restart request could not be persisted or triggered.
    #[error("self-restart failed: {0}")]
    RestartFailed(String),
    /// The service has been shut down; no new work is accepted.
    #[error("job service is shut down")]
    Shutdown,
    /// An empty lane name was rejected.
    #[error("lane name must not be empty")]
    EmptyLane,
    /// `wait` reached its deadline before the job became terminal.
    #[error("job `{id}` did not finish within {timeout_ms} ms")]
    Timeout {
        /// Job id.
        id: String,
        /// Deadline in milliseconds.
        timeout_ms: u64,
    },
    /// Workspace budget preflight refused the job (disk, RAM or concurrency cap).
    #[error("job budget exceeded for `{resource}`: requires {required}, available {available}")]
    BudgetExceeded {
        /// Budget resource name (`disk`, `ram`, `maxParallelHeavyJobs`, `maxParallelCargoTargets`).
        resource: String,
        /// Required bytes or concurrency slot count.
        required: u64,
        /// Sampled availability (bytes) or configured cap (slots).
        available: u64,
    },
}

/// Compatibility alias while migrating callers.
pub type LaneError = JobError;

/// Why [`crate::JobService::restore`] could not replay persisted jobs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// The persisted job source failed (store read or row decode).
    #[error("cannot load persisted jobs: {0}")]
    Source(String),
    /// A persisted row cannot be replayed without corrupting the queue.
    #[error("job `{id}` cannot be restored: {reason}")]
    Job {
        /// Job id.
        id: String,
        /// Human-readable reason.
        reason: String,
    },
}

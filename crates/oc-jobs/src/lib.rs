//! Job conveyor belt, scheduler, merge/split/hold coordinator controls,
//! self-restart checkpoints, and semaphore-enforced lane concurrency.

mod classifier;
mod config;
mod cron;
mod error;
mod service;
mod types;

pub use oc_observer::{Clock, SystemClock};

pub use classifier::classify;
pub use config::{DEFAULT_CONCURRENCY, DEFAULT_MAX_QUEUE, JobConfig, LaneConfig};
pub use error::{JobError, LaneError, RestoreError};
pub use service::{
    BoxFuture, CancellationTokens, JobEvents, JobRunner, JobService, JobSource, JobWatch,
    RestartHook,
};
pub use types::{
    EnqueueResult, Job, JobId, JobKind, JobRecord, JobScheduleSpec, JobState, LaneRequest,
    LaneStatus, MergeRequest, NewJob, RestartRequest, RestartWakeup, RunnerResult, SplitRequest,
    Ticket, TicketId, TicketState,
};

//! Job conveyor belt, scheduler, merge/split/hold coordinator controls,
//! self-restart checkpoints, and semaphore-enforced lane concurrency.

mod budget;
mod classifier;
mod config;
mod cron;
mod error;
mod service;
mod types;

pub use escape_observer::{Clock, SystemClock};

pub use budget::{
    GIB_BYTES, MIB_BYTES, ResourceAvailability, ResourceProbe, SystemResourceProbe,
    active_target_dirs, budgets_configured, check_budgets, is_cargo_lane, is_heavy_lane,
    parse_df_available_bytes, parse_mem_available_bytes, probe_path,
};
pub use classifier::classify;
pub use config::{DEFAULT_CONCURRENCY, DEFAULT_MAX_QUEUE, JobConfig, LaneConfig};
pub use cron::{
    format_iso_in_tz, next_cron_after_tz, next_every_due_ms, parse_automation_time_ms,
    parse_duration_ms, resolve_timezone, validate_cron_expr,
};
pub use error::{JobError, LaneError, RestoreError};
pub use service::{
    BoxFuture, CancellationTokens, DeployRunner, JobEvents, JobRunner, JobService, JobSource,
    JobWatch, RestartHook,
};
pub use types::{
    EnqueueResult, Job, JobId, JobKind, JobRecord, JobScheduleSpec, JobState, LaneRequest,
    LaneStatus, MergeRequest, NewJob, RestartRequest, RestartWakeup, RunnerResult, SplitRequest,
    Ticket, TicketId, TicketState,
};

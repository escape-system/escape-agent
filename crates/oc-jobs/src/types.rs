//! Public wire & state types for the `oc-jobs` conveyor belt and scheduler.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Opaque job identifier (`job_<n>`, or legacy restored `tkt_<n>`).
pub type JobId = String;

/// Compat alias while migrating callers.
pub type TicketId = JobId;

/// What kind of work a job represents on the conveyor belt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// Execute a shell command inside a lane (`cargo:*`, `node:*`, `default`, ...).
    #[default]
    Command,
    /// Deliver a scheduled or dependency-triggered prompt to a session.
    Prompt,
    /// Self-restart the server cleanly and resume `notify_session_id` after boot.
    Restart,
}

/// Optional timer / repeating / cron schedule attached to a job.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobScheduleSpec {
    /// One-shot relative delay from creation (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
    /// One-shot absolute instant (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<i64>,
    /// Repeating fixed interval (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_ms: Option<u64>,
    /// Five-field cron expression (`min hour dom month dow`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// Timezone (`UTC` or `±HH:MM`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    /// Repeating upper bound instant (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at_ms: Option<i64>,
    /// Maximum executions before finishing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs: Option<u32>,
}

/// Lifecycle state of a job on the conveyor belt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum JobState {
    /// Waiting until timer / cron `run_at_ms`.
    Scheduled {
        /// Epoch ms when due.
        #[serde(rename = "runAtMs")]
        run_at_ms: i64,
    },
    /// Waiting for one or more dependency jobs to finish cleanly.
    WaitingDep {
        /// Upstream job ids this job depends on.
        #[serde(rename = "dependsOn", default)]
        depends_on: Vec<String>,
    },
    /// Paused on the conveyor belt by `foreman` or operator until released.
    Held,
    /// Waiting in its lane's priority queue.
    Queued,
    /// Actively executing under a lane permit.
    Running,
    /// Checkpointed synchronously in SQLite right before process restart.
    PendingRestart,
    /// Finished with zero exit status (or successful prompt/restart wakeup).
    Succeeded {
        /// Process exit code (always `0`).
        exit: i32,
    },
    /// Finished with non-zero exit code, dependency failure, or crash interruption.
    Failed {
        /// Process exit code or `-1`.
        exit: i32,
        /// Human-readable failure reason.
        message: String,
    },
    /// Cancelled before completion (or split into child jobs).
    Cancelled,
    /// Folded into another compound job on the conveyor belt.
    Merged {
        /// Destination compound job id.
        #[serde(rename = "targetId")]
        target_id: String,
    },
}

/// Compat alias.
pub type TicketState = JobState;

impl JobState {
    /// Whether no further conveyor transition is possible for this job.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded { .. } | Self::Failed { .. } | Self::Cancelled | Self::Merged { .. }
        )
    }

    /// Short human-readable state name.
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Scheduled { .. } => "scheduled",
            Self::WaitingDep { .. } => "waiting_dep",
            Self::Held => "held",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::PendingRestart => "pending_restart",
            Self::Succeeded { .. } => "succeeded",
            Self::Failed { .. } => "failed",
            Self::Cancelled => "cancelled",
            Self::Merged { .. } => "merged",
        }
    }
}

/// Request to add a new job onto the conveyor belt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewJob {
    /// Work kind (defaults to `Command`).
    #[serde(default)]
    pub kind: JobKind,
    /// Command string for `Command` jobs (or optional pre-restart label).
    #[serde(default)]
    pub command: String,
    /// Working directory of the command.
    pub cwd: PathBuf,
    /// Higher values run first; equal priorities stay FIFO.
    #[serde(default)]
    pub priority: i32,
    /// Submitting session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    /// Session to notify on finish/schedule/restart (defaults to `owner_session`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_session_id: Option<String>,
    /// Whether terminal transitions enqueue an LLM inbox notification.
    #[serde(default)]
    pub notify_on_finish: bool,
    /// Prompt text for `Prompt` jobs or resume instructions for `Restart`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Reason / human summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional display label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Opaque git tree revision for automatic active-command coalescing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_rev: Option<String>,
    /// Upstream jobs that must succeed before this job enters `Queued`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Stage the job initially in `Held` instead of starting immediately.
    #[serde(default)]
    pub hold: bool,
    /// Optional timer / interval / cron schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<JobScheduleSpec>,
}

/// Outcome of [`crate::JobService::enqueue_detailed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueResult {
    /// Id of the job running or scheduled for the caller.
    pub id: JobId,
    /// `true` when an identical active command job was reused via `tree_rev`.
    pub subscribed: bool,
}

/// One persisted or live job on the conveyor belt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    /// Stable id (`job_<n>` or restored `tkt_<n>`).
    pub id: String,
    /// Job category (`command`, `prompt`, `restart`).
    #[serde(default)]
    pub kind: JobKind,
    /// Lane that owns execution concurrency.
    pub lane: String,
    /// Command string.
    pub command: String,
    /// Working directory.
    pub cwd: PathBuf,
    /// Dispatch priority.
    pub priority: i32,
    /// Submitting session, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    /// Target session notified when the job finishes / triggers / resumes restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_session_id: Option<String>,
    /// Whether terminal transitions trigger automatic LLM notification.
    #[serde(default)]
    pub notify_on_finish: bool,
    /// Prompt or post-restart resume prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Optional reason / intent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Current state on the conveyor.
    pub state: JobState,
    /// Upstream dependency job ids.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Parent job id when created by `split_job`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<String>,
    /// Target compound job id when merged into another job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
    /// Source job ids folded into this job by `merge_jobs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_from: Vec<String>,
    /// Optional recurring/delayed schedule spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<JobScheduleSpec>,
    /// Number of times a recurring/scheduled job has fired.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub run_count: u32,
    /// Epoch ms when the job entered the conveyor.
    pub queued_ms: i64,
    /// Epoch ms when execution began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    /// Epoch ms when terminal state was reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    /// File path holding combined stdout/stderr for command jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<PathBuf>,
    /// Opaque tree revision for active command coalescing (in-memory only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_rev: Option<String>,
    /// Coalesced/merged sessions waiting on this job.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribers: Vec<String>,
    /// Optional extra metadata (e.g. `splitInto`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// Compat alias.
pub type Ticket = Job;

/// Persisted snapshot restored at boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobRecord {
    /// Job id.
    pub id: String,
    /// Kind (`command` if omitted by legacy `lane_ticket` rows).
    #[serde(default)]
    pub kind: JobKind,
    /// Lane name.
    pub lane: String,
    /// Command string.
    #[serde(default)]
    pub command: String,
    /// Working directory.
    #[serde(default)]
    pub cwd: PathBuf,
    /// Dispatch priority.
    #[serde(default)]
    pub priority: i32,
    /// Submitting session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session: Option<String>,
    /// Notification target session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_session_id: Option<String>,
    /// Whether finish triggers LLM inbox notification.
    #[serde(default)]
    pub notify_on_finish: bool,
    /// Prompt / resume prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Reason / label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Persisted state.
    pub state: JobState,
    /// Dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Split parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<String>,
    /// Merge target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
    /// Merged sources.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_from: Vec<String>,
    /// Schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<JobScheduleSpec>,
    /// Run count.
    #[serde(default)]
    pub run_count: u32,
    /// Queued time.
    pub queued_ms: i64,
    /// Started time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<i64>,
    /// Finished time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    /// Output path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<PathBuf>,
    /// Subscribers/notification targets persisted when relevant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscribers: Vec<String>,
    /// Optional metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// Request to merge queued/held jobs into one compound command job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRequest {
    /// Candidate job ids (at least two).
    pub job_ids: Vec<String>,
    /// Optional explicit combined command (defaults to joining with `separator`).
    pub command: Option<String>,
    /// Join separator when `command` is `None` (defaults to `" && "`).
    pub separator: Option<String>,
    /// Override priority (defaults to max of merged jobs).
    pub priority: Option<i32>,
    /// Requesting session id (recorded if no owner exists).
    pub owner_session: Option<String>,
    /// Optional label for the merged job.
    pub label: Option<String>,
    /// Hold the merged job instead of immediately releasing it.
    pub hold: bool,
}

/// Request to split one job into parallel or sequential child jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitRequest {
    /// Target job id.
    pub job_id: String,
    /// Replacement commands (at least two).
    pub commands: Vec<String>,
    /// Chain child jobs sequentially via `depends_on` when `true`.
    pub sequential: bool,
    /// Override priority (defaults to parent priority).
    pub priority: Option<i32>,
    /// Optional human reason recorded on the split parent.
    pub reason: Option<String>,
}

/// Request to checkpoint and trigger a clean self-restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartRequest {
    /// Session requesting restart (receives post-boot wakeup).
    pub session_id: Option<String>,
    /// Human-readable reason for restart.
    pub reason: Option<String>,
    /// Prompt delivered to `session_id` after the restarted process boots.
    pub resume_prompt: Option<String>,
    /// Working directory fallback for the job row.
    pub cwd: PathBuf,
    /// Optional delay in milliseconds before triggering restart.
    pub delay_ms: Option<u64>,
    /// Optional dependency job ids that must succeed before restarting.
    pub depends_on: Vec<String>,
}

/// Pending wakeup emitted after a `PendingRestart` job finishes restoring on boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartWakeup {
    /// Persisted restart job id.
    pub job_id: String,
    /// Target session to notify/resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_session_id: Option<String>,
    /// Prompt supplied when requesting the restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_prompt: Option<String>,
    /// Restart reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When restart was requested (epoch ms).
    pub requested_ms: i64,
    /// Boot timestamp when restore processed it (epoch ms).
    pub boot_ms: i64,
    /// Measured downtime across the restart (`boot_ms - requested_ms`).
    pub downtime_ms: i64,
}

/// Snapshot of one lane used by `job(action="status")` and the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneStatus {
    /// Lane name (`cargo:<workspace>`, `network`, `restart`, ...).
    pub lane: String,
    /// Resolved concurrency.
    pub concurrency: usize,
    /// Runner slots currently occupied.
    pub running: usize,
    /// Jobs waiting in the runnable priority queue.
    pub queued: usize,
    /// Held jobs paused on this lane.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub held: usize,
    /// Scheduled / dependency-waiting jobs targeting this lane.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub scheduled: usize,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// Result reported by a [`crate::JobRunner`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerResult {
    /// Process exit code. Zero is success.
    pub exit: i32,
    /// Failure reason when `exit` is non-zero.
    pub message: Option<String>,
    /// Output file path captured by the runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<PathBuf>,
}

impl RunnerResult {
    /// A successful result.
    pub const fn success() -> Self {
        Self {
            exit: 0,
            message: None,
            output_path: None,
        }
    }

    /// A failed result with a reason.
    pub fn failure(exit: i32, message: impl Into<String>) -> Self {
        Self {
            exit,
            message: Some(message.into()),
            output_path: None,
        }
    }

    /// Attaches the captured output file path.
    #[must_use]
    pub fn with_output_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.output_path = Some(path.into());
        self
    }
}

/// Result of [`crate::classify`]: the lane a command belongs to and original command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneRequest {
    /// Resolved lane name.
    pub lane: String,
    /// The command string, unchanged.
    pub command: String,
}

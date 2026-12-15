//! Persisted job records, control requests, status snapshots, and runner results.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{JobKind, JobScheduleSpec, JobState};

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

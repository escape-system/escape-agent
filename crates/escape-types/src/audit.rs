//! Session Audit report wire types
//! (`docs/34-mission-runtime.md` §6.3, §8.1).
//!
//! Every type serializes camelCase (acronyms preserved as `ID`), omits optional
//! fields instead of emitting `null`, and uses [`BTreeMap`] for deterministic
//! map ordering. The report is computed on demand from durable indexed tables;
//! it is never persisted as a mutable counter row.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::policy::PolicyAlternative;

/// Default nudge count per blocker that flags a `verify_nudge_loop` warning.
pub const DEFAULT_AUDIT_VERIFY_NUDGE_LOOP: u64 = 3;
/// Default duplicate-denial count that flags a `policy_denial_pattern` warning.
pub const DEFAULT_AUDIT_POLICY_DENIAL_PATTERN: u64 = 3;
/// Default job lock wait in milliseconds that flags `job_lock_wait`.
pub const DEFAULT_AUDIT_JOB_LOCK_WAIT_MS: u64 = 60_000;

/// Configurable warning thresholds for a Session Audit report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuditThresholds {
    /// Nudge count per snapshot/blocker that triggers `verify_nudge_loop`.
    pub verify_nudge_loop: u64,
    /// Duplicate reason/tool denial count that triggers `policy_denial_pattern`.
    pub policy_denial_pattern: u64,
    /// Maximum job lock wait in milliseconds before `job_lock_wait`.
    pub job_lock_wait_ms: u64,
}

impl Default for AuditThresholds {
    fn default() -> Self {
        Self {
            verify_nudge_loop: DEFAULT_AUDIT_VERIFY_NUDGE_LOOP,
            policy_denial_pattern: DEFAULT_AUDIT_POLICY_DENIAL_PATTERN,
            job_lock_wait_ms: DEFAULT_AUDIT_JOB_LOCK_WAIT_MS,
        }
    }
}

impl AuditThresholds {
    /// Returns a copy overriding `verify_nudge_loop`.
    #[must_use]
    pub const fn with_verify_nudge_loop(mut self, value: u64) -> Self {
        self.verify_nudge_loop = value;
        self
    }

    /// Returns a copy overriding `policy_denial_pattern`.
    #[must_use]
    pub const fn with_policy_denial_pattern(mut self, value: u64) -> Self {
        self.policy_denial_pattern = value;
        self
    }

    /// Returns a copy overriding `job_lock_wait_ms`.
    #[must_use]
    pub const fn with_job_lock_wait_ms(mut self, value: u64) -> Self {
        self.job_lock_wait_ms = value;
        self
    }
}

/// Warning severity wire strings (`"warn"` | `"critical"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditSeverity {
    /// Degraded behavior or follow-up worth surfacing.
    Warn,
    /// Resource or safety condition requiring attention.
    Critical,
}

impl AuditSeverity {
    /// Wire/lowercase string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

/// One diagnostic warning in `warnings[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditWarning {
    /// Stable warning code, for example `verify_nudge_loop`.
    pub code: String,
    /// `"warn"` or `"critical"`.
    pub severity: AuditSeverity,
    /// Human/model-visible explanation.
    pub message: String,
    /// Aggregate count backing the warning, when meaningful.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
}

impl AuditWarning {
    /// Builds a warning with an optional count.
    #[must_use]
    pub fn new(
        code: impl Into<String>,
        severity: AuditSeverity,
        message: impl Into<String>,
        count: Option<u64>,
    ) -> Self {
        Self {
            code: code.into(),
            severity,
            message: message.into(),
            count,
        }
    }
}

/// One recent policy denial (`policy.recent[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRecentAudit {
    /// Stable denial reason code.
    #[serde(rename = "reasonCode")]
    pub reason_code: String,
    /// Denied action (`fs.write`, `process.exec`, …).
    pub action: String,
    /// Target resource.
    pub resource: String,
    /// Attempted tool, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Allowed alternative, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternative: Option<PolicyAlternative>,
    /// Denial time in epoch milliseconds.
    pub created: i64,
}

/// Policy denial section of the audit report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyAudit {
    /// Total denials in scope.
    pub denials: u64,
    /// Denial counts keyed by reason code (deterministic order).
    #[serde(rename = "byReason")]
    pub by_reason: BTreeMap<String, u64>,
    /// Most recent denials, newest first (bounded by the builder).
    pub recent: Vec<PolicyRecentAudit>,
}

/// One recent verification record (`verify.recent[]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRecentAudit {
    /// Verification id (`ver_…`), when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Repository root the verification ran in.
    #[serde(rename = "repoRoot")]
    pub repo_root: String,
    /// Snapshot digest the verification covered.
    #[serde(rename = "snapshotHash")]
    pub snapshot_hash: String,
    /// Recipe id, when the record came from a recipe.
    #[serde(rename = "recipeID", skip_serializing_if = "Option::is_none")]
    pub recipe_id: Option<String>,
    /// Command executed.
    pub command: String,
    /// `queued`, `running`, `passed`, `failed`, `timeout` or `cancelled`.
    pub status: String,
    /// Process exit code, when available.
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Duration in milliseconds, when available.
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Creation time in epoch milliseconds.
    pub created: i64,
}

/// Derived unverified state for one `(repoRoot, snapshotHash)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnverifiedAudit {
    /// Repository root.
    #[serde(rename = "repoRoot")]
    pub repo_root: String,
    /// Snapshot digest left unverified.
    #[serde(rename = "snapshotHash")]
    pub snapshot_hash: String,
    /// Repo-relative mutated files without passing verification.
    pub files: Vec<String>,
    /// Recent failed verification records for this snapshot, when any.
    #[serde(
        rename = "failedVerifications",
        skip_serializing_if = "Option::is_none"
    )]
    pub failed_verifications: Option<Vec<VerificationRecentAudit>>,
}

/// Verification and unverified-changes section of the audit report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyAudit {
    /// Total `verify_nudge` rows in scope.
    pub nudges: u64,
    /// Blockers whose nudge count reached the configured loop threshold.
    pub loops: u64,
    /// Derived unverified snapshots.
    pub unverified: Vec<UnverifiedAudit>,
    /// Most recent verification records, newest first.
    pub recent: Vec<VerificationRecentAudit>,
}

/// Background wait/detach counters from `wait.*` ledger events.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundAudit {
    /// `wait.background_requested` count.
    pub requests: u64,
    /// Background requests that detached nothing (`noop = true`).
    #[serde(rename = "noopRequests")]
    pub noop_requests: u64,
    /// `wait.detached` transitions.
    #[serde(rename = "detachedWaits")]
    pub detached_waits: u64,
    /// `wait.registered` minus distinct detached waits (saturating at zero).
    #[serde(rename = "foregroundWaits")]
    pub foreground_waits: u64,
}

/// Observer repair counts by non-destructive/destructive kind.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserverRepairsAudit {
    /// Notify repairs.
    pub notify: u64,
    /// Steer repairs.
    pub steer: u64,
    /// Requeue (idempotent retry-tool) repairs.
    pub requeue: u64,
    /// Checkpoint repairs.
    pub checkpoint: u64,
    /// Destructive cancel-tool repairs.
    #[serde(rename = "cancelTool")]
    pub cancel_tool: u64,
    /// Destructive subagent-restart repairs.
    #[serde(rename = "restartSubagent")]
    pub restart_subagent: u64,
    /// Destructive interrupt repairs.
    pub interrupt: u64,
}

/// Observer section of the audit report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserverAudit {
    /// Destructive repairs: `cancelTool + restartSubagent + interrupt` (and
    /// compact-context when present).
    pub cancellations: u64,
    /// Per-kind repair counts.
    pub repairs: ObserverRepairsAudit,
    /// Durable `mission_checkpoint` rows in scope.
    pub checkpoints: u64,
}

/// Aggregated job lock-wait statistics (milliseconds).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockWaitAudit {
    /// Sum of all positive lock waits.
    pub total: u64,
    /// Maximum observed lock wait.
    pub max: u64,
    /// Nearest-rank p95 lock wait (`ceil(0.95 * n) - 1`).
    pub p95: u64,
}

/// The job with the longest queue-to-start wait, when any waited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LongestWaitAudit {
    /// Job id (`job_…`).
    #[serde(rename = "jobID")]
    pub job_id: String,
    /// Lane name (`cargo:…`, `default`, …).
    pub lane: String,
    /// Queue-to-start wait in milliseconds.
    #[serde(rename = "waitedMs")]
    pub waited_ms: u64,
}

/// Jobs section of the audit report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobAudit {
    /// Jobs currently queued/scheduled/waiting.
    pub queued: u64,
    /// Jobs currently running.
    pub running: u64,
    /// Failed jobs in scope.
    pub failed: u64,
    /// Succeeded jobs in scope.
    pub succeeded: u64,
    /// Aggregate lock-wait statistics.
    #[serde(rename = "lockWaitMs")]
    pub lock_wait_ms: LockWaitAudit,
    /// Longest wait, omitted when no job waited.
    #[serde(rename = "longestWait", skip_serializing_if = "Option::is_none")]
    pub longest_wait: Option<LongestWaitAudit>,
}

/// Step and step-budget counters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepsAudit {
    /// Total durable `session.step.ended` events in scope.
    pub total: u64,
    /// Step count keyed by session id.
    #[serde(rename = "perSession")]
    pub per_session: BTreeMap<String, u64>,
    /// Mission-aware step-budget extensions granted.
    pub extensions: u64,
    /// Step-limit hard-cap hits.
    #[serde(rename = "limitHits")]
    pub limit_hits: u64,
}

/// Token totals for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionTokensAudit {
    /// Input tokens.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
}

/// Token usage totals.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokensAudit {
    /// Total input tokens.
    pub input: u64,
    /// Total output tokens.
    pub output: u64,
    /// Per-session input/output totals keyed by session id.
    #[serde(rename = "bySession")]
    pub by_session: BTreeMap<String, SessionTokensAudit>,
}

/// Compaction and peak-context counters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextAudit {
    /// Completed compactions (`session.compaction.ended`).
    pub compactions: u64,
    /// Maximum `input + output` tokens observed on one step.
    #[serde(rename = "peakTokens")]
    pub peak_tokens: u64,
}

/// Usage section of the audit report.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAudit {
    /// Step counters.
    pub steps: StepsAudit,
    /// Token counters.
    pub tokens: TokensAudit,
    /// Context/compaction counters.
    pub context: ContextAudit,
}

/// Sampled resource state and active target directories.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceAudit {
    /// Free disk bytes on the workspace filesystem, when sampled.
    #[serde(rename = "diskFreeBytes", skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes: Option<u64>,
    /// Available RAM bytes, when sampled.
    #[serde(rename = "ramAvailableBytes", skip_serializing_if = "Option::is_none")]
    pub ram_available_bytes: Option<u64>,
    /// Active target directories (manifest `budgets.targetDir` and/or
    /// `CARGO_TARGET_DIR`), when known.
    #[serde(rename = "activeTargetDirs", skip_serializing_if = "Option::is_none")]
    pub active_target_dirs: Option<Vec<String>>,
}

/// Full on-demand Session Audit report (`GET /api/session/{sid}/audit`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAuditReport {
    /// Audited session id (`ses_…`).
    #[serde(rename = "sessionID")]
    pub session_id: String,
    /// `"tree"` (root-resolved subtree) or `"session"` (single session).
    pub scope: String,
    /// Report generation time in epoch milliseconds.
    pub generated: i64,
    /// Policy denials.
    pub policy: PolicyAudit,
    /// Verification and unverified changes.
    pub verify: VerifyAudit,
    /// Background wait counters.
    pub background: BackgroundAudit,
    /// Observer repairs and cancellations.
    pub observer: ObserverAudit,
    /// Jobs and lock waits.
    pub jobs: JobAudit,
    /// Steps, tokens and compaction counters.
    pub usage: UsageAudit,
    /// Resource sample.
    pub resources: ResourceAudit,
    /// Diagnostic warnings derived from [`AuditThresholds`].
    pub warnings: Vec<AuditWarning>,
}

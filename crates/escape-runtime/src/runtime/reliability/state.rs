use std::collections::{BTreeSet, HashMap};

use escape_observer::GoalJobSummary;

#[derive(Debug, Default)]
pub(crate) struct ReliabilityState {
    pub(super) mutations: HashMap<String, TreeMutationState>,
    pub(super) retries: HashMap<String, PendingRetry>,
}

#[derive(Debug, Default)]
pub(super) struct TreeMutationState {
    pub(super) unverified_files: BTreeSet<String>,
    pub(super) failed_verifications: Vec<VerificationIssue>,
    pub(super) degraded_verifications: Vec<VerificationIssue>,
    pub(super) last_mutation_ms: i64,
    pub(super) last_verified_ms: i64,
}

#[derive(Debug, Clone)]
pub(super) struct VerificationIssue {
    pub(super) command: String,
    pub(super) label: String,
    pub(super) at_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingRetry {
    pub(crate) attempt: u32,
    pub(crate) job_id: Option<String>,
    pub(crate) at_ms: i64,
    pub(crate) message: String,
    pub(crate) dispatched_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PendingRetryView {
    pub session_id: String,
    pub attempt: u32,
    pub at_ms: i64,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct TreeRuntimeSnapshot {
    pub busy_sessions: Vec<String>,
    pub waiting_user: bool,
    pub retries: Vec<PendingRetryView>,
    pub jobs: Vec<GoalJobSummary>,
}

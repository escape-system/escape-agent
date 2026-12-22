//! Loop-local state and phase control for one turn's step loop.

use escape_llm::LlmMessage;
use escape_subagents::CostBudget;

use crate::compaction::CompactionConfig;

use super::super::budget::{BudgetPolicy, ToolObservation};
use super::super::stall::StallGuard;
use super::super::types::ExecutionOutcome;

/// Pending hidden continuation splice to inject on the next step request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingContinuation {
    None,
    OutputLimit,
    EmptyResponse,
}

/// Persistent state owned by `run_steps` across loop iterations.
pub(super) struct RunState {
    pub(super) context: Vec<LlmMessage>,
    pub(super) compacted_at_estimate: Option<u64>,
    pub(super) auto_compactions: usize,
    pub(super) length_continuations: usize,
    pub(super) empty_response_continuations: usize,
    pub(super) stop_hook_blocks: u32,
    pub(super) pending_continuation: PendingContinuation,
    pub(super) pending_stop_hook: Option<String>,
    pub(super) last_step_had_successful_tool: bool,
    pub(super) pending_verify_nudge: Option<String>,
    pub(super) pending_stall_notice: Option<String>,
    pub(super) stall_guard: StallGuard,
    pub(super) step_number: usize,
    pub(super) cap: usize,
    pub(super) grants: Vec<usize>,
    pub(super) observations: Vec<ToolObservation>,
    pub(super) compaction: CompactionConfig,
    pub(super) guard_armed: bool,
    pub(super) cost_budget: Option<CostBudget>,
    pub(super) policy: BudgetPolicy,
}

/// Control flow returned by one `run_steps` phase.
#[allow(clippy::large_enum_variant)]
pub(super) enum StepControl<T> {
    /// The phase completed and the loop continues with its value.
    Next(T),
    /// The phase already reset loop inputs (overflow compaction); restart the loop.
    Restart,
    /// The turn finished with a terminal outcome.
    Finished(ExecutionOutcome),
}

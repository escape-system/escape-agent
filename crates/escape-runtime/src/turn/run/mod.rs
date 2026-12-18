//! The turn step loop: steered inbox promotion, step budget, threshold and
//! overflow auto-compaction, request splices, streaming and step settlement.

mod after;
mod boundary;
mod helpers;
mod request;
mod state;
mod steer;
mod steps;
mod stream_call;

use helpers::{can_run_tool_step_next, is_coordinated_worker, is_instruction_mutating_tool};

/// Automatic compactions one turn may run, threshold and overflow combined
/// (`docs/04-agent-runtime.md`: "at most 3 auto-compactions per turn").
const MAX_AUTO_COMPACTIONS_PER_TURN: usize = 3;

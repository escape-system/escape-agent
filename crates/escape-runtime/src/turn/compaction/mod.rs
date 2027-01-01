//! Context compaction: inbox/steered triggers, summary execution, failure
//! recording, and deterministic context preparation.

mod acp_metadata;
mod activity;
mod candidates;
mod entry;
mod execute;
mod execute_finish;
mod execute_run;
mod failure;
mod handoff;
mod harness;
mod inbox;
mod keep;
mod mission_state;
mod prepare;
mod stream;
mod structured;
mod types;

#[cfg(test)]
mod tests;

pub use handoff::{
    HandoffBoxDraft, HandoffLevel, HandoffSummary, sanitize_box_key, unique_box_key,
};
#[cfg(test)]
pub(in crate::turn) use prepare::shorten_messages_for_compaction;
pub(in crate::turn) use prepare::{
    is_context_overflow_message, microcompact_stale_tool_results,
    shorten_messages_for_compaction_to_limit,
};
pub use structured::{FileActivity, StructuredSummary, format_summary_or_raw};
pub(in crate::turn) use types::CompactionRequest;

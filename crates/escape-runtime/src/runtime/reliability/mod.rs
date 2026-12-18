//! Runtime reliability helpers:
//! - Session-tree code mutation vs verification tracking (`Goal` ↔ `escape-jobs`)
//! - Recoverable `503`/`429`/transport delayed auto-retry via `JobService`
//! - Auto-reopen of terminal/blocked goals on follow-up user prompts
//! - Bounded boot crash recovery auto-resume

mod activity;
mod goal;
mod retry;
mod state;
mod tree;

pub(crate) use state::{PendingRetry, ReliabilityState};
pub use state::{PendingRetryView, TreeRuntimeSnapshot};

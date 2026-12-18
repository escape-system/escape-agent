//! Boot recovery for executions interrupted by a process crash.
//!
//! Claims live in the actor map, so a new runtime starts with none. What can
//! survive is durable state: assistant messages with no completion stamp and
//! tool parts still `streaming`/`running`. Both are repaired before any event is
//! published, then sessions with deliverable inbox rows are woken with at most
//! eight concurrent notifications.

mod boot;
mod child;
mod mission;
mod repair;
mod verify;

pub(crate) use repair::repair_compaction;

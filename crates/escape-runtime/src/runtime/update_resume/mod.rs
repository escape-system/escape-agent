//! Verbatim state snapshot & replay for planned self-update restarts.
//!
//! Unlike a crash (`kill -9`), a planned self-update pauses new actor wakeups
//! (while still durably appending incoming prompts to SQLite `session_inbox`),
//! drains briefly, snapshots every live session/coordinator/worker/retry/job/
//! goal/mission/automation, and replays everything cleanly on the new binary
//! with zero false `"failed"` alarms and zero crash-loop counter penalties.

include!("snapshot.rs");
include!("resume.rs");

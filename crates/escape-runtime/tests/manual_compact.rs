//! Manual (`POST /api/session/:sid/compact`) and observer compaction delivery.
//!
//! A `compaction` inbox row must reach the actor, run exactly once and be
//! consumed whether the model succeeds or fails. Every test is offline: temp
//! SQLite, temp config, scripted model.

#[path = "manual_compact/acp.rs"]
mod acp;
#[path = "manual_compact/context.rs"]
mod context;
#[path = "manual_compact/graded.rs"]
mod graded;
#[path = "manual_compact/lifecycle.rs"]
mod lifecycle;
#[path = "manual_compact/manual.rs"]
mod manual;
#[path = "manual_compact/support.rs"]
mod support;

//! `/api/shell` and persistent-PTY alias scenario tests.
//!
//! Shell commands and terminals spawn real OS processes; tests that cannot
//! spawn on the host report a skip. A static lock serialises tests because the
//! shell manager is process-global.

#[path = "shells/persistent_pty.rs"]
mod persistent_pty;
#[path = "shells/pipelines.rs"]
mod pipelines;
#[path = "shells/round_trip/mod.rs"]
mod round_trip;
#[path = "shells/session.rs"]
mod session;
#[path = "shells/support.rs"]
mod support;

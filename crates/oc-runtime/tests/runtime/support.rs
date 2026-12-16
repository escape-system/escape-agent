//! Shared fixtures for the runtime integration tests: the scripted model, the
//! recording event sink, permission handlers and the temp-store harness.
//!
//! This file stays the module root (declared from `tests/runtime.rs` via
//! `#[path = "runtime/support.rs"]`) and re-exports every helper from its
//! cohesive submodules so existing `crate::support::<item>` paths keep working.

#[path = "support/fakes.rs"]
mod fakes;
#[path = "support/harness.rs"]
mod harness;
#[path = "support/observer.rs"]
mod observer;
#[path = "support/scripts.rs"]
mod scripts;
#[path = "support/session.rs"]
mod session;

pub(crate) use fakes::*;
pub(crate) use harness::*;
pub(crate) use observer::*;
pub(crate) use scripts::*;
pub(crate) use session::*;

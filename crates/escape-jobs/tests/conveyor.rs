//! Offline deterministic tests for conveyor scheduling, timers, dependencies,
//! merge/split/hold/release, and durable self-restart checkpoints + wakeups.

#[path = "conveyor/backoff.rs"]
mod backoff;
#[path = "conveyor/dependencies.rs"]
mod dependencies;
#[path = "conveyor/merge_split.rs"]
mod merge_split;
#[path = "conveyor/regressions/mod.rs"]
mod regressions;
#[path = "conveyor/restart.rs"]
mod restart;
#[path = "conveyor/support.rs"]
mod support;
#[path = "conveyor/timers.rs"]
mod timers;

//! Nested-spawn integration tests.
//!
//! A `general` child may spawn its own children (bounded by
//! `subagents.max_depth`/`allow_spawn`), while `explore` keeps its built-in
//! `subagent` deny and stays read-only. Everything runs offline against a temp
//! SQLite database and a scripted model client.

#[path = "nested_spawn/interrupt.rs"]
mod interrupt;
#[path = "nested_spawn/spawn.rs"]
mod spawn;
#[path = "nested_spawn/support.rs"]
mod support;

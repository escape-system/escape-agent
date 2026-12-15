//! Agent-tree rows, goals, observation strips and observer repairs
//! (`docs/08-goals-observer.md`, `docs/19-agentic-integration.md`).
//!
//! These rows are plain tables, not event-sourced: writes go through the same
//! writer transaction but never allocate a session sequence.

mod goals;
mod nodes;
mod observations;
mod repairs;
mod types;

pub use types::{GoalPatch, NewGoal, NewObservation, NewRepair, SessionNodeRow};

//! Subagent completion waiting, watcher spawning, outcome persistence and
//! result delivery.

mod child;
mod delivery;
mod foreground;
mod watcher;

#[cfg(test)]
mod tests;

pub(crate) use delivery::{apply_step_limit, deliver_subagent_result};
pub(in crate::subagent) use foreground::{enqueue_prompt, finish_foreground};
pub(in crate::subagent) use watcher::{
    effective_child_timeout, spawn_coordinator_watcher, spawn_talk_reply_watcher, spawn_watcher,
};

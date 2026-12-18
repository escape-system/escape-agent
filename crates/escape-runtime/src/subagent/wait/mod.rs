//! Subagent completion waiting, watcher spawning, outcome persistence and
//! result delivery.

mod child;
mod delivery;
mod foreground;
mod watcher;

#[cfg(test)]
mod tests;

use escape_tools::ToolError;
use escape_types::{WaitKind, WaitStatus};

use crate::runtime::{Runtime, WaitHandle};

pub(crate) use delivery::{apply_step_limit, deliver_subagent_result};
pub(in crate::subagent) use foreground::{enqueue_prompt, finish_foreground};
pub(in crate::subagent) use watcher::{
    effective_child_timeout, spawn_coordinator_watcher_tracked, spawn_talk_reply_watcher,
    spawn_watcher, spawn_watcher_tracked,
};

/// Register a subagent wait owned by the session whose turn is blocked.
pub(in crate::subagent) async fn register_subagent_wait(
    runtime: &Runtime,
    session_id: &str,
    child: &str,
    can_background: bool,
    initial: WaitStatus,
) -> Result<WaitHandle, ToolError> {
    let tool_call_id = crate::turn::current_tool_call_id().unwrap_or_default();
    runtime
        .register_wait(
            session_id,
            tool_call_id,
            WaitKind::Subagent,
            child,
            can_background,
            initial,
        )
        .await
        .map_err(|error| ToolError::new(error.to_string()))
}

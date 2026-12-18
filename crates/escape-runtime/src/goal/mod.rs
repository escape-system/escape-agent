//! Goal tools and the `oc/goal` prompt block (`docs/08` §6).
//!
//! A goal belongs to a root session; the store enforces one active goal per
//! root. The tools never decide completion themselves: `goal_complete` records
//! evidence, bumps the round counter and asks the observer to judge. Only the
//! observer may set `done`.
//!
//! `progress` and `blocked_reason` have no column in the goal schema, so
//! `goal_update` records them as a synthetic note while the durable machine
//! state lives in the goal row.

use std::sync::Arc;

use escape_tools::ToolRegistry;

use crate::runtime::Runtime;

mod render;
mod tools;
mod util;

#[cfg(test)]
mod tests;

pub use render::render_goal;

use tools::{GoalCompleteTool, GoalSetTool, GoalStatusTool, GoalUpdateTool};

/// Build the goal tool set for one runtime.
#[derive(Clone, Debug)]
pub struct GoalTools {
    runtime: Runtime,
}

impl GoalTools {
    #[must_use]
    pub fn new(runtime: Runtime) -> Self {
        Self { runtime }
    }

    /// Registry entries: `goal_set`, `goal_update`, `goal_complete` and
    /// `goal_status`.
    #[must_use]
    pub fn registry(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(GoalSetTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(GoalUpdateTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(GoalCompleteTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(GoalStatusTool {
            runtime: self.runtime.clone(),
        }));
        registry
    }
}

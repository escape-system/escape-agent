use std::sync::Arc;

use escape_tools::ToolRegistry;

use crate::runtime::Runtime;

use super::compact::CompactContextTool;
use super::delete::BoxDeleteTool;
use super::edit::BoxEditTool;
use super::list::BoxListTool;
use super::meta::BoxMetaTool;
use super::read::BoxReadTool;
use super::search::BoxSearchTool;
use super::write::BoxWriteTool;

/// Build the box tool set for one runtime.
#[derive(Clone, Debug)]
pub struct BoxTools {
    runtime: Runtime,
}

impl BoxTools {
    #[must_use]
    pub fn new(runtime: Runtime) -> Self {
        Self { runtime }
    }

    /// Registry entries: `box_list`, `box_read`, `box_write`, `box_edit`,
    /// `box_search`, `box_meta`, `box_delete` and `compact_context`.
    #[must_use]
    pub fn registry(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(BoxListTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(BoxReadTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(BoxWriteTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(BoxEditTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(BoxSearchTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(BoxMetaTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(BoxDeleteTool {
            runtime: self.runtime.clone(),
        }));
        registry.register(Arc::new(CompactContextTool {
            runtime: self.runtime.clone(),
        }));
        registry
    }
}

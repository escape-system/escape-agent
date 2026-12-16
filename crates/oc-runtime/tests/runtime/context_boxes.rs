//! Context boxes: tools, permissions, prompt index and compaction survival
//! (`docs/25-context-boxes.md`).
//!
//! Every test is offline: temp SQLite, temp config tree, scripted model.

#[path = "context_boxes/access_control.rs"]
mod access_control;
#[path = "context_boxes/compaction.rs"]
mod compaction;
#[path = "context_boxes/helpers.rs"]
mod helpers;
#[path = "context_boxes/prompt_index.rs"]
mod prompt_index;
#[path = "context_boxes/write_contract.rs"]
mod write_contract;

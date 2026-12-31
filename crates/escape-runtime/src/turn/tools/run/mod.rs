//! Tool execution pipeline for a resolved turn.

mod execution;
mod post_edit;
mod shell_config;
mod verification;

pub(super) use execution::run_tool;
pub(in crate::turn) use post_edit::maybe_attach_post_edit_intelligence;
pub(in crate::turn) use shell_config::build_shell_run_config;
pub(in crate::turn) use verification::record_tree_verification_for_tool;

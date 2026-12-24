//! Turn-end verification guard for coding edits (Hermes Agent `verify_on_stop` port).
//!
//! Intercepts turn finish when code files were modified without a subsequent
//! passing test or build command, prompting the agent to run verification.
//! Enabled by default; disable with `verify_on_stop: false` (or
//! `agent.verify_on_stop: false`) or `ESCAPE_VERIFY_ON_STOP=0|false|no|off`.
//!
//! P0 classification and scoping live beside the parser (`shell_parse`,
//! `shell_verify`, `shell_override`, `repo`) while durable ledger recording
//! and derived unverified state live in `derive`.

mod async_pipeline;
mod code_files;
mod config;
mod derive;
mod heredoc;
mod nudge;
mod reattach;
mod recipe;
mod repo;
mod shell_metadata;
mod shell_nested;
mod shell_override;
mod shell_parse;
mod shell_scripts;
mod shell_split;
mod shell_verify;
mod watcher;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_classify;
#[cfg(test)]
mod tests_ledger;

pub use async_pipeline::QueuedVerification;
pub use code_files::is_code_file;
pub use config::verify_on_stop_enabled;
pub use nudge::build_repo_verification_nudge_for_owner;
#[allow(unused_imports)]
pub use nudge::build_repo_verification_nudge_with_degraded;
pub use shell_override::{VerificationOverride, verification_override};
/// Returns whether `command` is verification, honoring an explicit tool/job
/// metadata override (`{verification: true}` or object).
#[must_use]
pub fn command_is_verification(
    command: &str,
    metadata: Option<&serde_json::Map<String, serde_json::Value>>,
) -> bool {
    verification_override(metadata).is_some() || is_verification_command(command)
}
pub use shell_verify::is_verification_command;

#[allow(unused_imports)]
pub use nudge::build_verification_nudge_with_radar;

pub(in crate::turn) use derive::{
    VerificationObservation, record_mutation_groups, record_verification_nudge,
};
pub(in crate::turn) use heredoc::strip_inert_heredocs;
pub(in crate::turn) use recipe::is_managed_verification_metadata;
pub(crate) use recipe::{metadata_is_degraded, metadata_map_is_degraded};
pub(in crate::turn) use repo::{RepoFileGroup, group_changed_files};
pub(in crate::turn) use shell_metadata::{shell_failure_reason, shell_verification_pending};
pub(in crate::turn) use shell_nested::nested_shell_commands;
pub(in crate::turn) use shell_parse::{ShellSegment, strip_command_wrappers, tokenize_shell};
pub(crate) use shell_split::split_shell_segments;
pub(in crate::turn) use shell_split::{is_piped_stream_shaper, split_shell_pipeline_segments};

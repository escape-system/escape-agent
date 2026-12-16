//! Turn-end verification guard for coding edits (Hermes Agent `verify_on_stop` port).
//!
//! Intercepts turn finish when code files were modified without a subsequent
//! passing test or build command, prompting the agent to run verification.
//! Enabled by default; disable with `verify_on_stop: false` (or
//! `agent.verify_on_stop: false`) or `OPENCODE_VERIFY_ON_STOP=0|false|no|off`.

mod code_files;
mod config;
mod heredoc;
mod nudge;
mod shell_metadata;
mod shell_nested;
mod shell_parse;
mod shell_split;
mod shell_verify;

#[cfg(test)]
mod tests;

pub use code_files::is_code_file;
pub use config::verify_on_stop_enabled;
pub use nudge::build_verification_nudge_with_radar;
pub use shell_verify::is_verification_command;

pub(in crate::turn) use heredoc::strip_inert_heredocs;
pub(in crate::turn) use shell_metadata::{shell_failure_reason, shell_verification_pending};
pub(in crate::turn) use shell_nested::nested_shell_commands;
pub(in crate::turn) use shell_parse::{ShellSegment, strip_command_wrappers, tokenize_shell};
pub(in crate::turn) use shell_split::{
    is_piped_stream_shaper, split_shell_pipeline_segments, split_shell_segments,
};

//! Turn execution adapter for external official agent harnesses (such as
//! Antigravity `agy acp`) that own their own loop, tools, and OAuth state.

mod driver;
mod events;
mod policy;
mod prompt;

pub(super) use prompt::format_transcript_summary;

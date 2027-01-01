//! Canonical OpenCode-compatible tool taxonomy and vendor tool normalization.
//!
//! External runtime agents (`agy`, Claude Code, Codex, Gemini CLI, GitHub Copilot,
//! Kiro, Goose, and ACP Registry agents) emit vendor-specific tool names and input
//! keys (`run_command`, `view_file`, `replace_file_content`, `Bash`, `Read`, `Edit`,
//! `CommandLine`, `AbsolutePath`, `TargetContent`, ...).
//!
//! Every runtime agent passes through [`normalize_vendor_tool_call`] so transcripts,
//! SSE events, permission summaries, and the UI speak one typed canonical language
//! while keeping the original raw tool name under `native.tool` for audit/debugging.

include!("normalize.rs");
include!("metadata_and_tests.rs");

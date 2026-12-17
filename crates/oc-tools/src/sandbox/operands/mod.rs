//! Shell command operand extraction for the pre-tool secret guard.
//!
//! Inspects only file-operand positions: argv path arguments, redirection
//! targets and path globs in operand positions. Prompts, echo strings, regex
//! patterns (for `grep`, `sed`, `awk`, `find -name`, ...) and heredoc bodies
//! are never treated as file operands (`docs/34-mission-runtime.md` §4.1).

#![allow(clippy::too_many_lines)] // argv/wrapper analysis is branchy by nature.

mod lexer;
mod network;
mod scan;
mod search;

use lexer::{extract_nested_scripts, split_clauses, strip_heredocs};
use scan::scan_clause;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    Heredoc,
    HereString,
    Other,
}

#[derive(Debug)]
enum Token {
    Word(String),
    Redir(RedirKind),
}

type Hit = Option<(String, &'static str)>;

/// Scans a shell command string for protected file operands.
pub(crate) fn scan_shell_command(command: &str) -> Hit {
    let stripped = strip_heredocs(command);
    let (outer, nested_scripts) = extract_nested_scripts(&stripped);
    for nested in nested_scripts {
        if let Some(hit) = scan_shell_command(&nested) {
            return Some(hit);
        }
    }
    for clause in split_clauses(&outer) {
        if let Some(hit) = scan_clause(clause) {
            return Some(hit);
        }
    }
    None
}

//! Shell Command Safety Guards (Hermes `terminal_tool_guards` + hardline floor port).
//!
//! Provides two essential protection layers before commands reach the OS shell:
//! 1. Hardline Blocklist: refuses irreversible destructive operations (root wipe, raw disk write, fork bombs).
//! 2. Long-Lived Foreground Interceptor: catches servers (e.g. `vite`, `npm run dev`) and shell-level
//!    backgrounding (`&`, `nohup`) that would hang the foreground turn until the 120s timeout.

mod foreground;
mod hardline;
mod parse;
#[cfg(test)]
mod tests;

use foreground::check_foreground_long_lived;
use hardline::is_hardline_blocked;
use parse::{ClauseSep, split_shell_clauses, strip_trailing_comment};

/// Checks whether a shell command is safe to execute in foreground.
///
/// Returns `Ok(())` if execution may proceed, or an error description if blocked.
pub fn check_shell_command(command: &str) -> Result<(), &'static str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    // 1. Hardline blocklist ALWAYS runs first (never exempt `# --help` / `--version`).
    if is_hardline_blocked(trimmed) {
        return Err(
            "Blocked by hardline safety guard: this command performs an irreversible, \
             destructive system operation (root/home wipe, raw disk write, or system shutdown).",
        );
    }

    // 2. Informational queries for non-hardline commands are exempt.
    if is_help_or_version(trimmed) {
        return Ok(());
    }

    // 3. Foreground long-lived / unmanaged background process check
    if let Some(reason) = check_foreground_long_lived(trimmed) {
        return Err(reason);
    }

    Ok(())
}

fn is_help_or_version(cmd: &str) -> bool {
    let uncommented = strip_trailing_comment(cmd);
    let clauses = split_shell_clauses(uncommented.trim());
    if clauses.len() != 1 || clauses[0].1 != ClauseSep::End {
        return false;
    }
    let lower = clauses[0].0.trim().to_lowercase();
    let before_double_dash = lower.split(" -- ").next().unwrap_or(&lower);
    let mut tokens = before_double_dash.split_whitespace();
    let _cmd = tokens.next();
    tokens.any(|tok| matches!(tok, "--help" | "-h" | "--version" | "-v"))
}

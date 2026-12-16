use std::path::Path;

use super::shell_parse::extract_shell_c_script;
use super::{split_shell_segments, strip_command_wrappers, tokenize_shell};

/// Checks whether a shell command executes a real test, check, lint, or build verification command
/// in any pipeline/command segment, ignoring non-executing references like `echo` or `grep`.
#[must_use]
pub fn is_verification_command(command: &str) -> bool {
    split_shell_segments(command)
        .into_iter()
        .any(|segment| segment_runs_verification(&segment))
}

fn segment_runs_verification(segment: &str) -> bool {
    let tokens = tokenize_shell(segment);
    let idx = strip_command_wrappers(&tokens);
    if idx >= tokens.len() {
        return false;
    }

    let raw_cmd = tokens[idx].to_ascii_lowercase();
    let cmd = Path::new(&raw_cmd)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&raw_cmd);
    let args: Vec<String> = tokens[idx + 1..]
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    if matches!(cmd, "sh" | "bash" | "zsh" | "dash")
        && let Some(script) = extract_shell_c_script(&args)
    {
        return is_verification_command(script);
    }
    matches_verification_cmd(cmd, &args)
}

fn matches_verification_cmd(cmd: &str, args: &[String]) -> bool {
    match cmd {
        "pytest" | "py.test" | "vitest" | "jest" | "ctest" => true,
        "cargo" => {
            let mut idx = 0usize;
            if args.first().is_some_and(|a| a.starts_with('+')) {
                idx += 1;
            }
            while let Some(arg) = args.get(idx) {
                if !arg.starts_with('-') {
                    break;
                }
                let needs_val = matches!(
                    arg.as_str(),
                    "--manifest-path" | "--target-dir" | "--config" | "--color" | "-p"
                );
                idx += if needs_val && !arg.contains('=') {
                    2
                } else {
                    1
                };
            }
            match args.get(idx).map(String::as_str) {
                Some("test" | "check" | "clippy" | "build" | "nextest") => true,
                Some("fmt") => args.iter().any(|arg| arg == "--check"),
                _ => false,
            }
        }
        "npm" => match args.first().map(String::as_str) {
            Some("test" | "t") => true,
            Some("run") => args
                .get(1)
                .is_some_and(|s| s == "test" || s.starts_with("test:") || s == "check"),
            _ => false,
        },
        "npx" => args
            .first()
            .is_some_and(|s| matches!(s.as_str(), "test" | "vitest" | "jest" | "playwright")),
        "yarn" | "pnpm" | "bun" => match args.first().map(String::as_str) {
            Some("test") => true,
            Some("run") => args
                .get(1)
                .is_some_and(|s| s == "test" || s.starts_with("test:")),
            _ => false,
        },
        "python" | "python3" => matches!(
            (
                args.first().map(String::as_str),
                args.get(1).map(String::as_str)
            ),
            (Some("-m"), Some("pytest" | "unittest")) | (Some("test"), _)
        ),
        "uv" => {
            args.first().map(String::as_str) == Some("run")
                && args
                    .get(1)
                    .is_some_and(|s| matches!(s.as_str(), "pytest" | "py.test" | "unittest"))
        }
        "go" => args.first().map(String::as_str) == Some("test"),
        "make" | "gmake" => args
            .iter()
            .any(|a| !a.starts_with('-') && matches!(a.as_str(), "test" | "check")),
        "mvn" | "mvnw" | "gradle" | "gradlew" => args
            .iter()
            .any(|a| !a.starts_with('-') && matches!(a.as_str(), "test" | "check" | "verify")),
        _ => false,
    }
}

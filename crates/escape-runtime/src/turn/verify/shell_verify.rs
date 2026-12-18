use std::path::Path;

use super::shell_parse::extract_shell_c_script;
use super::shell_parse::{
    FlockCommand, extract_flock_command, strip_command_wrappers, tokenize_shell,
    xargs_command_start,
};
use super::shell_scripts::is_known_verification_script;
use super::shell_split::split_shell_segments;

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
    tokens_run_verification(&tokens)
}

fn tokens_run_verification(tokens: &[String]) -> bool {
    let idx = strip_command_wrappers(tokens);
    let Some(raw_cmd) = tokens.get(idx) else {
        return false;
    };
    let raw_cmd = raw_cmd.to_ascii_lowercase();
    let cmd = Path::new(&raw_cmd)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&raw_cmd);
    let tail = &tokens[idx + 1..];

    if cmd == "flock" {
        return match extract_flock_command(tokens, idx) {
            Some(FlockCommand::Script(script)) => is_verification_command(&script),
            Some(FlockCommand::Args(start)) => tokens_run_verification(&tokens[start..]),
            None => false,
        };
    }
    if cmd == "xargs" {
        return xargs_command_start(tail)
            .is_some_and(|start| tokens_run_verification(&tail[start..]));
    }
    if matches!(cmd, "sh" | "bash" | "zsh" | "dash" | "ksh") {
        if let Some(script) = extract_shell_c_script(tail) {
            return is_verification_command(script);
        }
        if first_positional(tail).is_some_and(is_known_verification_script) {
            return true;
        }
    }
    if matches!(cmd, "python" | "python3" | "py" | "node")
        && first_positional(tail).is_some_and(is_known_verification_script)
    {
        return true;
    }
    if is_known_verification_script(&raw_cmd) {
        return true;
    }

    let args: Vec<String> = tail.iter().map(|arg| arg.to_ascii_lowercase()).collect();
    matches_verification_cmd(cmd, &args)
}

fn first_positional(args: &[String]) -> Option<&str> {
    for arg in args {
        if arg == "--" {
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        return Some(arg.as_str());
    }
    None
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
                    "--manifest-path"
                        | "--target-dir"
                        | "--config"
                        | "--color"
                        | "-p"
                        | "--package"
                        | "--features"
                        | "-f"
                        | "--target"
                        | "--profile"
                        | "-z"
                        | "--exclude"
                        | "--jobs"
                        | "-j"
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
        "python" | "python3" | "py" => matches!(
            (
                args.first().map(String::as_str),
                args.get(1).map(String::as_str)
            ),
            (Some("-m"), Some("pytest" | "unittest" | "py.test")) | (Some("test"), _)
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
            .any(|a| !a.starts_with('-') && matches!(a.as_str(), "test" | "check" | "verify")),
        "mvn" | "mvnw" | "gradle" | "gradlew" => args
            .iter()
            .any(|a| !a.starts_with('-') && matches!(a.as_str(), "test" | "check" | "verify")),
        _ => false,
    }
}

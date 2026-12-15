//! Build-command classifier.
//!
//! The classifier never evaluates a shell. It splits the command string into
//! hard segments (`&&`, `||`, `|`, `;`, newline), parses each with
//! [`shell_words`], and returns **one** [`LaneRequest`] for the first segment
//! that names a build/test command. Chained commands are therefore not split
//! into several tickets here: the `shell` tool submits one ticket per command
//! string, and the lane covers the whole chain.
//!
//! Workspace resolution:
//!
//! - cargo/rustc: nearest ancestor `Cargo.toml` that declares
//!   `[workspace]`; otherwise the nearest `Cargo.toml` (package root);
//! - node package managers: nearest ancestor `package.json`;
//! - all other families: the canonical working directory.
//!
//! When no manifest is found the canonical working directory is used, so a
//! command run outside a project is still serialized rather than escaping the
//! lane. Paths are canonicalized before they become part of the lane key.

mod shell;

use std::path::{Path, PathBuf};

use crate::types::LaneRequest;
use shell::{
    canonical_or_self, cargo_workspace, command_name, node_workspace, skip_wrappers, split_segments,
};

/// Classifies a shell command into a lane resource key.
///
/// Returns `None` when no segment names a supported build/test command.
pub fn classify(command: &str, cwd: &Path) -> Option<LaneRequest> {
    let mut effective_cwd = cwd.to_path_buf();
    let mut matched = None;
    for segment in split_segments(command) {
        let Some(tokens) = parse_segment(segment) else {
            continue;
        };
        if let Some(dir) = cd_target(&tokens) {
            effective_cwd = effective_cwd.join(dir);
            continue;
        }
        if let Some((family, nested_cwd)) = classify_tokens(&tokens, &effective_cwd) {
            if let Some(nested) = nested_cwd {
                effective_cwd = nested;
            } else if family == Family::Cargo
                && let Some(manifest_dir) = cargo_manifest_dir(&tokens)
            {
                effective_cwd = effective_cwd.join(manifest_dir);
            }
            matched = Some(family);
            break;
        }
    }
    let family = matched?;
    let root = match family {
        Family::Cargo => cargo_workspace(&effective_cwd),
        Family::Node => node_workspace(&effective_cwd),
        Family::Go | Family::Python | Family::Dotnet | Family::Gradle | Family::Maven => {
            canonical_or_self(&effective_cwd)
        }
    };
    Some(LaneRequest {
        lane: format!("{}:{}", family.prefix(), root.to_string_lossy()),
        command: command.to_owned(),
    })
}

fn cd_target(tokens: &[String]) -> Option<&str> {
    if tokens.first().map(String::as_str) != Some("cd") {
        return None;
    }
    first_non_option(tokens.get(1..)?).filter(|target| *target != "-")
}

fn cargo_manifest_dir(tokens: &[String]) -> Option<PathBuf> {
    let mut index = 0;
    while let Some(token) = tokens.get(index) {
        if let Some(path) = token.strip_prefix("--manifest-path=") {
            return Path::new(path).parent().map(Path::to_path_buf);
        }
        if token == "--manifest-path" {
            let path = tokens.get(index + 1)?;
            return Path::new(path).parent().map(Path::to_path_buf);
        }
        index += 1;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Cargo,
    Node,
    Go,
    Python,
    Dotnet,
    Gradle,
    Maven,
}

impl Family {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Node => "node",
            Self::Go => "go",
            Self::Python => "python",
            Self::Dotnet => "dotnet",
            Self::Gradle => "gradle",
            Self::Maven => "maven",
        }
    }
}

const CARGO_SUBCOMMANDS: &[&str] = &["build", "test", "clippy", "nextest", "run", "check", "fmt"];

fn parse_segment(segment: &str) -> Option<Vec<String>> {
    if segment.trim().is_empty() {
        return None;
    }
    shell_words::split(segment)
        .ok()
        .filter(|tokens| !tokens.is_empty())
}

fn classify_tokens(tokens: &[String], cwd: &Path) -> Option<(Family, Option<PathBuf>)> {
    let index = skip_wrappers(tokens);
    let name = command_name(tokens.get(index)?);
    let args = tokens.get(index + 1..).unwrap_or_default();
    if matches!(name.as_str(), "sh" | "bash" | "zsh" | "dash")
        && let Some(script) = extract_shell_c_script(args)
    {
        return classify_nested(script, cwd);
    }
    let family = match name.as_str() {
        "cargo" => cargo_subcommand(args).then_some(Family::Cargo),
        "rustc" => Some(Family::Cargo),
        "npm" | "pnpm" | "bun" | "yarn" => node_command(args).then_some(Family::Node),
        "go" => go_test(args).then_some(Family::Go),
        "pytest" => Some(Family::Python),
        "python" | "python3" | "py" => python_pytest(args).then_some(Family::Python),
        "uv" => uv_pytest(args).then_some(Family::Python),
        "dotnet" => first_non_option(args)
            .is_some_and(|word| word == "test")
            .then_some(Family::Dotnet),
        "gradle" | "gradlew" => Some(Family::Gradle),
        "mvn" | "mvnw" => Some(Family::Maven),
        _ => None,
    }?;
    Some((family, None))
}

fn classify_nested(script: &str, cwd: &Path) -> Option<(Family, Option<PathBuf>)> {
    let mut effective_cwd = cwd.to_path_buf();
    for segment in split_segments(script) {
        let Some(tokens) = parse_segment(segment) else {
            continue;
        };
        if let Some(dir) = cd_target(&tokens) {
            effective_cwd = effective_cwd.join(dir);
            continue;
        }
        if let Some((family, nested_cwd)) = classify_tokens(&tokens, &effective_cwd) {
            let final_cwd = if let Some(nested) = nested_cwd {
                nested
            } else if family == Family::Cargo
                && let Some(manifest_dir) = cargo_manifest_dir(&tokens)
            {
                effective_cwd.join(manifest_dir)
            } else {
                effective_cwd
            };
            return Some((family, Some(final_cwd)));
        }
    }
    None
}

fn extract_shell_c_script(args: &[String]) -> Option<&str> {
    for (index, arg) in args.iter().enumerate() {
        let is_c = arg == "-c"
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.chars().skip(1).all(char::is_alphabetic)
                && arg.contains('c'));
        if is_c {
            return args.get(index + 1).map(String::as_str);
        }
    }
    None
}

fn cargo_subcommand(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(token) = args.get(index) {
        if token.starts_with('+') {
            index += 1;
            continue;
        }
        if token.starts_with('-') {
            index += if !token.contains('=') && cargo_option_takes_value(token) {
                2
            } else {
                1
            };
            continue;
        }
        return CARGO_SUBCOMMANDS.contains(&token.as_str());
    }
    false
}

fn cargo_option_takes_value(option: &str) -> bool {
    matches!(
        option,
        "--manifest-path" | "--target-dir" | "--config" | "--color" | "--jobs" | "-j" | "-Z"
    )
}

fn node_command(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(token) = args.get(index) {
        if token.starts_with('-') {
            index += if !token.contains('=') && node_option_takes_value(token) {
                2
            } else {
                1
            };
            continue;
        }
        if token == "run" || token == "run-script" {
            let mut script = index + 1;
            while args.get(script).is_some_and(|arg| arg.starts_with('-')) {
                script += 1;
            }
            return script < args.len();
        }
        return matches!(
            token.as_str(),
            "test" | "build" | "lint" | "check" | "typecheck"
        );
    }
    false
}

fn node_option_takes_value(option: &str) -> bool {
    matches!(
        option,
        "--prefix"
            | "--userconfig"
            | "--cache"
            | "--registry"
            | "--cwd"
            | "--dir"
            | "-C"
            | "--workspace"
            | "-w"
            | "--filter"
            | "-F"
            | "--reporter"
            | "--loglevel"
    )
}

fn go_test(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(token) = args.get(index) {
        if token == "-C" {
            index += 2;
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        return token == "test";
    }
    false
}

fn python_pytest(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(token) = args.get(index) {
        if token == "-m" {
            return args.get(index + 1).is_some_and(|module| {
                matches!(module.as_str(), "pytest" | "py.test" | "unittest")
            });
        }
        if token == "-c" {
            index += 2;
        } else {
            index += 1;
        }
    }
    false
}

fn uv_pytest(args: &[String]) -> bool {
    args.first().map(String::as_str) == Some("run")
        && args
            .get(1)
            .is_some_and(|tool| matches!(tool.as_str(), "pytest" | "py.test" | "unittest"))
}

fn first_non_option(args: &[String]) -> Option<&str> {
    args.iter()
        .find(|token| !token.starts_with('-'))
        .map(String::as_str)
}

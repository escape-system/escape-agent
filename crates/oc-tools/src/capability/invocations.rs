use std::path::Path;

use super::lexer::{split_shell_pipeline_segments, strip_command_wrappers, tokenize_shell};

/// One executable command found in a shell command (outer or nested payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInvocation {
    /// Index into [`ParsedShell::segments`] of the outer segment.
    pub outer_segment: usize,
    /// Lowercase executable basename.
    pub bin: String,
    /// Arguments after wrapper stripping.
    pub args: Vec<String>,
    /// Raw command text for this invocation.
    pub raw: String,
    /// Path-like operands (non-redirection) seen for this invocation.
    pub path_operands: Vec<String>,
    /// Redirection output targets (`>`, `>>`, `2>`, `&>`) for this invocation.
    pub write_operands: Vec<String>,
}

/// Result of parsing one shell command string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedShell {
    pub segments: Vec<super::lexer::ShellSegment>,
    pub invocations: Vec<ShellInvocation>,
}

fn shell_c_script(args: &[String]) -> Option<&str> {
    for (i, arg) in args.iter().enumerate() {
        let is_c = arg == "-c"
            || (arg.starts_with('-')
                && !arg.starts_with("--")
                && arg.chars().skip(1).all(char::is_alphabetic)
                && arg.contains('c'));
        if is_c {
            return args.get(i + 1).map(String::as_str);
        }
    }
    None
}

fn xargs_command_start(args: &[String]) -> Option<usize> {
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            return (i + 1 < args.len()).then_some(i + 1);
        }
        if arg.starts_with("--") {
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg, false), |(name, _)| (name, true));
            let takes_value = matches!(
                name,
                "--arg-file"
                    | "--delimiter"
                    | "--eof"
                    | "--replace"
                    | "--max-lines"
                    | "--max-args"
                    | "--max-procs"
                    | "--max-chars"
                    | "--process-slot-var"
            );
            i += if takes_value && !inline && i + 1 < args.len() {
                2
            } else {
                1
            };
            continue;
        }
        if matches!(
            arg,
            "-a" | "-d" | "-E" | "-e" | "-I" | "-i" | "-L" | "-n" | "-P" | "-s"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(i);
    }
    None
}

enum FlockParts {
    Script(String),
    Args(usize),
}

fn flock_command(tokens: &[String], idx: usize) -> Option<FlockParts> {
    let mut i = idx + 1;
    let mut lock_seen = false;
    while i < tokens.len() {
        let arg = tokens[i].as_str();
        if arg == "--" {
            i += 1;
            continue;
        }
        if matches!(arg, "-c" | "--command") {
            return tokens
                .get(i + 1)
                .map(|script| FlockParts::Script(script.clone()));
        }
        if arg.starts_with("-c") && arg.len() > 2 {
            return Some(FlockParts::Script(arg[2..].to_owned()));
        }
        if matches!(arg, "-w" | "--timeout" | "-E" | "--conflict-exit-code") {
            i += 2;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            i += 1;
            continue;
        }
        if !lock_seen {
            lock_seen = true;
            i += 1;
            continue;
        }
        return Some(FlockParts::Args(i));
    }
    None
}

fn extract_nested_scripts(segment: &str, out: &mut Vec<String>) {
    let chars: Vec<char> = segment.chars().collect();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' {
            i += 2;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single {
            let prefix = if (ch == '$' && chars.get(i + 1) == Some(&'('))
                || (!in_double && (ch == '<' || ch == '>') && chars.get(i + 1) == Some(&'('))
            {
                Some(2)
            } else {
                None
            };
            if let Some(plen) = prefix {
                let (inner, next) = scan_paren(&chars, i + plen);
                if let Some(inner) = inner {
                    out.push(inner);
                }
                i = next;
                continue;
            }
            if ch == '`' {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != '`' {
                    if chars[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
                if j < chars.len() {
                    let inner: String = chars[i + 1..j].iter().collect();
                    if !inner.trim().is_empty() {
                        out.push(inner.trim().to_owned());
                    }
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn scan_paren(chars: &[char], start: usize) -> (Option<String>, usize) {
    let mut depth = 1usize;
    let mut j = start;
    let mut single = false;
    let mut double = false;
    while j < chars.len() {
        let c = chars[j];
        if c == '\\' {
            j += 2;
            continue;
        }
        if c == '\'' && !double {
            single = !single;
        } else if c == '"' && !single {
            double = !double;
        } else if !single && !double {
            if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth -= 1;
                if depth == 0 {
                    let inner: String = chars[start..j].iter().collect();
                    let trimmed = inner.trim();
                    return ((!trimmed.is_empty()).then(|| trimmed.to_owned()), j + 1);
                }
            }
        }
        j += 1;
    }
    (None, j)
}

/// Extracts nested shell scripts/commands (substitutions, `sh -c`, `eval`,
/// `xargs`, `flock -c`) hidden inside one shell segment.
#[must_use]
pub fn nested_shell_commands(segment: &str) -> Vec<String> {
    let mut nested = Vec::new();
    extract_nested_scripts(segment, &mut nested);
    let tokens = tokenize_shell(segment);
    let idx = strip_command_wrappers(&tokens);
    if idx < tokens.len() {
        let raw = tokens[idx].to_ascii_lowercase();
        let cmd = Path::new(&raw)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&raw);
        let tail = &tokens[idx + 1..];
        if matches!(cmd, "sh" | "bash" | "zsh" | "dash" | "ksh")
            && let Some(script) = shell_c_script(tail)
        {
            let trimmed = script.trim();
            if !trimmed.is_empty() {
                nested.push(trimmed.to_owned());
            }
        } else if cmd == "eval" {
            let joined = tail.join(" ");
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                nested.push(trimmed.to_owned());
            }
        } else if cmd == "xargs"
            && let Some(start) = xargs_command_start(tail)
        {
            let joined = tail[start..].join(" ");
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                nested.push(trimmed.to_owned());
            }
        } else if cmd == "flock"
            && let Some(parts) = flock_command(&tokens, idx)
        {
            match parts {
                FlockParts::Script(script) => nested.push(script),
                FlockParts::Args(start) => nested.push(tokens[start..].join(" ")),
            }
        }
    }
    nested
}

const REDIR_OUT_ARG: &[&str] = &[">", ">>", "2>", "2>>", "&>", "&>>"];

fn glued_redirection_target(token: &str) -> Option<&str> {
    for prefix in ["2>>", "2>", "&>>", "&>", ">>", ">"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            if !rest.is_empty() && !rest.starts_with('&') && !rest.contains('>') {
                return Some(rest);
            }
            return None;
        }
    }
    None
}

fn path_like_operand(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') || token.contains("://") {
        return false;
    }
    if token.contains('/') || token.starts_with('~') || token.starts_with('$') {
        return true;
    }
    if let Some((_, ext)) = token.rsplit_once('.')
        && !ext.is_empty()
        && ext.len() <= 8
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return true;
    }
    false
}

fn extract_path_operands(tokens: &[String]) -> (Vec<String>, Vec<String>) {
    let mut read_out: Vec<String> = Vec::new();
    let mut write_out: Vec<String> = Vec::new();
    let mut skip_next = false;
    for (index, token) in tokens.iter().enumerate() {
        if skip_next {
            skip_next = false;
            continue;
        }
        if REDIR_OUT_ARG.contains(&token.as_str()) {
            if let Some(next) = tokens.get(index + 1) {
                if !write_out.contains(next) {
                    write_out.push(next.clone());
                }
                skip_next = true;
            }
            continue;
        }
        if token == "<" {
            if let Some(next) = tokens.get(index + 1)
                && !read_out.contains(next)
            {
                read_out.push(next.clone());
            }
            skip_next = true;
            continue;
        }
        if let Some(target) = glued_redirection_target(token) {
            let owned = target.to_owned();
            if !write_out.contains(&owned) {
                write_out.push(owned);
            }
            continue;
        }
        if index > 0 && path_like_operand(token) && !read_out.contains(token) {
            read_out.push(token.clone());
        }
    }
    (read_out, write_out)
}

fn collect_invocations(segment: &str, outer: usize, out: &mut Vec<ShellInvocation>, depth: usize) {
    if depth > 6 {
        return;
    }
    let tokens = tokenize_shell(segment);
    let idx = strip_command_wrappers(&tokens);
    if idx >= tokens.len() {
        return;
    }
    let raw_cmd = tokens[idx].to_ascii_lowercase();
    let bin = Path::new(&raw_cmd)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&raw_cmd)
        .to_owned();
    let tail = &tokens[idx + 1..];
    for nested in nested_shell_commands(segment) {
        collect_invocations(&nested, outer, out, depth + 1);
    }
    let (path_operands, write_operands) = extract_path_operands(&tokens[idx..]);
    if matches!(
        bin.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "eval" | "xargs" | "flock"
    ) {
        if bin == "xargs" && xargs_command_start(tail).is_none() {
            out.push(ShellInvocation {
                outer_segment: outer,
                bin,
                args: tail.to_vec(),
                raw: segment.trim().to_owned(),
                path_operands,
                write_operands,
            });
        }
        return;
    }
    out.push(ShellInvocation {
        outer_segment: outer,
        bin,
        args: tail.to_vec(),
        raw: segment.trim().to_owned(),
        path_operands,
        write_operands,
    });
}

/// Parses a shell command into segments and flattened executable invocations
/// (wrappers, nested scripts, substitutions and heredocs handled).
#[must_use]
pub fn parse_shell_command(command: &str) -> ParsedShell {
    let segments = split_shell_pipeline_segments(command);
    let mut invocations = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let trimmed = segment.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        collect_invocations(trimmed, index, &mut invocations, 0);
    }
    ParsedShell {
        segments,
        invocations,
    }
}

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct ShellSegment {
    pub(in crate::turn) text: String,
    pub(in crate::turn) piped_from_prev: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) enum FlockCommand {
    /// `flock ... -c <script>`: the script string needs shell re-parsing.
    Script(String),
    /// Command arguments start at this token index.
    Args(usize),
}

/// Strips leading env assignments and command wrappers (`command`, `time`,
/// `nohup`, `env`, `nice`, `timeout`) returning the command token index.
pub(in crate::turn) fn strip_command_wrappers(tokens: &[String]) -> usize {
    let mut idx = skip_env_assignments(tokens, 0);
    while idx < tokens.len() {
        let lower = tokens[idx].to_ascii_lowercase();
        let bin = Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&lower);
        match bin {
            "command" | "time" | "nohup" => {
                idx += 1;
            }
            "env" => {
                idx += 1;
                while idx < tokens.len() {
                    let arg = &tokens[idx];
                    if arg == "--" {
                        idx += 1;
                        break;
                    }
                    if matches!(
                        arg.as_str(),
                        "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
                    ) && idx + 1 < tokens.len()
                    {
                        idx += 2;
                    } else if arg.starts_with('-') || is_env_assignment(arg) {
                        idx += 1;
                    } else {
                        break;
                    }
                }
            }
            "nice" => {
                idx += 1;
                while idx < tokens.len() {
                    let arg = &tokens[idx];
                    if arg == "--" {
                        idx += 1;
                        break;
                    }
                    if matches!(arg.as_str(), "-n" | "--adjustment") && idx + 1 < tokens.len() {
                        idx += 2;
                    } else if arg.starts_with('-') {
                        idx += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" => {
                idx += 1;
                while idx < tokens.len() {
                    let arg = &tokens[idx];
                    if arg == "--" {
                        idx += 1;
                        break;
                    }
                    if !arg.starts_with('-') || arg == "-" {
                        break;
                    }
                    let (name, has_inline) = arg
                        .split_once('=')
                        .map_or((arg.as_str(), false), |(n, _)| (n, true));
                    let needs_val = matches!(name, "-k" | "--kill-after" | "-s" | "--signal");
                    let attached_short = !name.starts_with("--")
                        && name.len() > 2
                        && (name.starts_with("-k") || name.starts_with("-s"));
                    idx += if needs_val && !has_inline && !attached_short && idx + 1 < tokens.len()
                    {
                        2
                    } else {
                        1
                    };
                }
                // The first non-option token is the duration, then the command.
                if idx < tokens.len() {
                    idx += 1;
                }
            }
            _ => break,
        }
        idx = skip_env_assignments(tokens, idx);
    }
    idx
}

/// Parses `flock [options] <lock> [-c <script> | command ...]`.
pub(in crate::turn) fn extract_flock_command(
    tokens: &[String],
    idx: usize,
) -> Option<FlockCommand> {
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
                .map(|script| FlockCommand::Script(script.clone()));
        }
        if arg.starts_with("-c") && arg.len() > 2 {
            return Some(FlockCommand::Script(arg[2..].to_owned()));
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
        return Some(FlockCommand::Args(i));
    }
    None
}

pub(super) fn extract_shell_c_script(args: &[String]) -> Option<&str> {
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

/// Finds where a trailing command starts after `xargs` options/placeholder.
pub(in crate::turn) fn xargs_command_start(args: &[String]) -> Option<usize> {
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
        if (arg.starts_with("-I")
            || arg.starts_with("-L")
            || arg.starts_with("-n")
            || arg.starts_with("-P")
            || arg.starts_with("-s")
            || arg.starts_with("-d")
            || arg.starts_with("-E")
            || arg.starts_with("-a"))
            && arg.len() > 2
        {
            i += 1;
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

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !key.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn skip_env_assignments(tokens: &[String], mut idx: usize) -> usize {
    while idx < tokens.len() && is_env_assignment(&tokens[idx]) {
        idx += 1;
    }
    idx
}

pub(in crate::turn) fn tokenize_shell(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in segment.chars() {
        if escaped {
            current.push(ch);
            in_token = true;
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            in_token = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            in_token = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            in_token = true;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if in_token {
                tokens.push(std::mem::take(&mut current));
                in_token = false;
            }
            continue;
        }
        current.push(ch);
        in_token = true;
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

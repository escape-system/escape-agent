use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct ShellSegment {
    pub(in crate::turn) text: String,
    pub(in crate::turn) piped_from_prev: bool,
}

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
                    if arg == "-u" && idx + 1 < tokens.len() {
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
                if idx < tokens.len() && tokens[idx] == "-n" {
                    idx = (idx + 2).min(tokens.len());
                } else if idx < tokens.len() && tokens[idx].starts_with('-') {
                    idx += 1;
                }
            }
            "timeout" => {
                idx += 1;
                while idx < tokens.len() && tokens[idx].starts_with('-') {
                    let needs_val = matches!(
                        tokens[idx].as_str(),
                        "-k" | "-s" | "--kill-after" | "--signal"
                    );
                    idx += if needs_val && idx + 1 < tokens.len() {
                        2
                    } else {
                        1
                    };
                }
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

use std::path::Path;

use super::shell_parse::extract_shell_c_script;
use super::{strip_command_wrappers, tokenize_shell};

/// Extracts nested shell scripts/commands hidden inside command substitutions
/// (`$(...)`, `` `...` ``), process substitutions (`<(...)`, `>(...)`),
/// `sh/bash/zsh/dash/ksh -c ...`, `eval ...`, or `xargs <cmd>` so permission
/// checks inspect inner payloads instead of stopping at the outer command name.
pub(in crate::turn) fn nested_shell_commands(segment: &str) -> Vec<String> {
    let mut nested = Vec::new();
    extract_command_substitutions(segment, &mut nested);

    let tokens = tokenize_shell(segment);
    let idx = strip_command_wrappers(&tokens);
    if idx < tokens.len() {
        let raw_cmd = tokens[idx].to_ascii_lowercase();
        let cmd = Path::new(&raw_cmd)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&raw_cmd);
        let tail = &tokens[idx + 1..];
        if matches!(cmd, "sh" | "bash" | "zsh" | "dash" | "ksh")
            && let Some(script) = extract_shell_c_script(tail)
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
            && let Some(cmd_start) = xargs_command_start(tail)
        {
            let joined = tail[cmd_start..].join(" ");
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                nested.push(trimmed.to_owned());
            }
        }
    }
    nested
}

fn extract_command_substitutions(segment: &str, nested: &mut Vec<String>) {
    let bytes = segment.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while i < bytes.len() {
        let Some(ch) = segment[i..].chars().next() else {
            break;
        };
        let step = ch.len_utf8();
        if escaped {
            escaped = false;
            i += step;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            i += step;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            i += step;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            i += step;
            continue;
        }
        if !in_single {
            let paren_prefix = if segment[i..].starts_with("$(")
                || (!in_double
                    && (segment[i..].starts_with("<(") || segment[i..].starts_with(">(")))
            {
                Some(2usize)
            } else {
                None
            };
            if let Some(plen) = paren_prefix {
                i = scan_balanced_paren_sub(segment, i + plen, nested);
                continue;
            }
            if ch == '`' {
                i = scan_backtick_sub(segment, i + step, nested);
                continue;
            }
        }
        i += step;
    }
}

fn scan_balanced_paren_sub(segment: &str, start: usize, nested: &mut Vec<String>) -> usize {
    let mut depth = 1usize;
    let mut sub_single = false;
    let mut sub_double = false;
    let mut sub_esc = false;
    let mut j = start;
    while j < segment.len() {
        let Some(c) = segment[j..].chars().next() else {
            break;
        };
        let clen = c.len_utf8();
        if sub_esc {
            sub_esc = false;
        } else if c == '\\' && !sub_single {
            sub_esc = true;
        } else if c == '\'' && !sub_double {
            sub_single = !sub_single;
        } else if c == '"' && !sub_single {
            sub_double = !sub_double;
        } else if !sub_single && !sub_double {
            if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth -= 1;
                if depth == 0 {
                    let inner = segment[start..j].trim();
                    if !inner.is_empty() {
                        nested.push(inner.to_owned());
                    }
                    return j + clen;
                }
            }
        }
        j += clen;
    }
    j
}

fn scan_backtick_sub(segment: &str, start: usize, nested: &mut Vec<String>) -> usize {
    let mut sub_esc = false;
    let mut j = start;
    while j < segment.len() {
        let Some(c) = segment[j..].chars().next() else {
            break;
        };
        let clen = c.len_utf8();
        if sub_esc {
            sub_esc = false;
        } else if c == '\\' {
            sub_esc = true;
        } else if c == '`' {
            let inner = segment[start..j].trim();
            if !inner.is_empty() {
                nested.push(inner.to_owned());
            }
            return j + clen;
        }
        j += clen;
    }
    j
}

fn xargs_command_start(args: &[String]) -> Option<usize> {
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            return (i + 1 < args.len()).then_some(i + 1);
        }
        if matches!(
            arg,
            "-a" | "--arg-file"
                | "-d"
                | "--delimiter"
                | "-E"
                | "-e"
                | "--eof"
                | "-I"
                | "-i"
                | "--replace"
                | "-L"
                | "--max-lines"
                | "-n"
                | "--max-args"
                | "-P"
                | "--max-procs"
                | "-s"
                | "--max-chars"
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

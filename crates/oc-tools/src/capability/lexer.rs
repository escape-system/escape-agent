use std::path::Path;

/// One shell pipeline/list segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellSegment {
    pub text: String,
    pub piped_from_prev: bool,
}

fn find_heredoc_marker(line: &str, from: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = from;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'<' {
            if i + 2 < bytes.len() && bytes[i + 2] == b'<' {
                i += 3;
                continue;
            }
            if i > 0 && bytes[i - 1] == b'<' {
                i += 1;
                continue;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

struct HeredocOpen {
    delimiter: String,
    quoted: bool,
    start: usize,
    end: usize,
}

fn detect_heredoc(line: &str) -> Option<HeredocOpen> {
    let start = find_heredoc_marker(line, 0)?;
    let mut pos = start + 2;
    if line[pos..].starts_with('-') {
        pos += 1;
    }
    pos += line[pos..].len() - line[pos..].trim_start_matches([' ', '\t']).len();
    let mut delimiter = String::new();
    let mut quoted = false;
    let mut consumed = 0usize;
    let mut chars = line[pos..].char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\'' | '"' => {
                quoted = true;
                let mut closed = false;
                for (j, inner) in chars.by_ref() {
                    if inner == ch {
                        consumed = j + inner.len_utf8();
                        closed = true;
                        break;
                    }
                    delimiter.push(inner);
                }
                if !closed {
                    return None;
                }
            }
            '\\' => {
                quoted = true;
                let (_, next) = chars.next()?;
                delimiter.push(next);
                consumed = idx + 1 + next.len_utf8();
            }
            c if c.is_whitespace() || matches!(c, ';' | '&' | '|' | ')' | '<' | '>') => break,
            c => {
                delimiter.push(c);
                consumed = idx + c.len_utf8();
            }
        }
    }
    if delimiter.is_empty() {
        return None;
    }
    let end = pos + consumed;
    if find_heredoc_marker(line, end).is_some() {
        return None;
    }
    Some(HeredocOpen {
        delimiter,
        quoted,
        start,
        end,
    })
}

const INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "ash",
    "mksh",
    "csh",
    "tcsh",
    "fish",
    "python",
    "python2",
    "python3",
    "perl",
    "ruby",
    "node",
    "pwsh",
    "powershell",
    "eval",
    "source",
    ".",
    "xargs",
    "ssh",
    "su",
    "sudo",
    "doas",
];

fn rewrite_heredoc_write(line: &str, rest: &str) -> String {
    let tokens = tokenize_shell(rest);
    let target = match tokens.as_slice() {
        [cmd, redir, path] if cmd == "cat" && matches!(redir.as_str(), ">" | ">>") => {
            Some((redir == ">>", path.as_str()))
        }
        [cmd, glued] if cmd == "cat" => glued
            .strip_prefix(">>")
            .map(|p| (true, p))
            .or_else(|| glued.strip_prefix('>').map(|p| (false, p))),
        _ => None,
    };
    match target {
        Some((append, path))
            if !path.is_empty()
                && !path.contains(['$', '`', '(', ')', ';', '&', '|', '<', '>']) =>
        {
            if append {
                format!("tee -a {path}")
            } else {
                format!("tee {path}")
            }
        }
        _ => line.to_owned(),
    }
}

/// Removes inert data-only heredoc bodies and rewrites `cat > path <<EOF`
/// writes to `tee path` so rule evaluation sees the real command.
#[must_use]
pub fn strip_inert_heredocs(command: &str) -> String {
    if !command.contains("<<") {
        return command.to_owned();
    }
    let lines: Vec<&str> = command.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if let Some(open) = detect_heredoc(line)
            && let Some(rel_end) = lines[i + 1..].iter().position(|candidate| {
                let cmp = candidate.trim_start_matches('\t');
                cmp == open.delimiter
            })
        {
            let end = i + 1 + rel_end;
            let rest = format!("{} {}", &line[..open.start], &line[open.end..]);
            let body = &lines[i + 1..end];
            let feeds_interpreter = tokenize_shell(&rest).iter().any(|tok| {
                let lower = tok.to_ascii_lowercase();
                let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
                INTERPRETERS.contains(&base.trim_end_matches(".exe"))
            });
            let expanding = !open.quoted
                && body
                    .iter()
                    .any(|line| line.contains("$(") || line.contains('`'));
            if !feeds_interpreter && !expanding {
                out.push(rewrite_heredoc_write(line, &rest));
                i = end + 1;
                continue;
            }
        }
        out.push(line.to_owned());
        i += 1;
    }
    out.join("\n")
}

/// Splits a shell command into pipeline/list segments (quote-aware, heredocs
/// stripped first).
#[must_use]
pub fn split_shell_pipeline_segments(command: &str) -> Vec<ShellSegment> {
    let stripped = strip_inert_heredocs(command);
    let command = stripped.as_str();
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut piped_from_prev = false;

    while let Some(ch) = chars.next() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            current.push(ch);
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
            continue;
        }
        if !in_single && !in_double {
            if ch == '#' && (current.is_empty() || current.ends_with(char::is_whitespace)) {
                for next in chars.by_ref() {
                    if next == '\n' {
                        segments.push(ShellSegment {
                            text: std::mem::take(&mut current),
                            piped_from_prev,
                        });
                        piped_from_prev = false;
                        break;
                    }
                }
                continue;
            }
            match ch {
                ';' | '\n' => {
                    segments.push(ShellSegment {
                        text: std::mem::take(&mut current),
                        piped_from_prev,
                    });
                    piped_from_prev = false;
                    continue;
                }
                '&' => {
                    let prev_redir = current.chars().next_back();
                    let next_redir = chars.peek().is_some_and(|next| *next == '>');
                    if matches!(prev_redir, Some('>' | '<')) || next_redir {
                        current.push(ch);
                        continue;
                    }
                    if chars.peek() == Some(&'&') {
                        let _ = chars.next();
                    }
                    segments.push(ShellSegment {
                        text: std::mem::take(&mut current),
                        piped_from_prev,
                    });
                    piped_from_prev = false;
                    continue;
                }
                '|' => {
                    let is_or = chars.peek() == Some(&'|');
                    let is_pipe_amp = chars.peek() == Some(&'&');
                    if is_or || is_pipe_amp {
                        let _ = chars.next();
                    }
                    segments.push(ShellSegment {
                        text: std::mem::take(&mut current),
                        piped_from_prev,
                    });
                    piped_from_prev = !is_or;
                    continue;
                }
                _ => {}
            }
        }
        current.push(ch);
    }
    if !current.trim().is_empty() {
        segments.push(ShellSegment {
            text: current,
            piped_from_prev,
        });
    }
    segments
}

/// Tokenizes one shell segment (quotes/escapes stripped).
#[must_use]
pub fn tokenize_shell(segment: &str) -> Vec<String> {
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

fn is_env_assignment(token: &str) -> bool {
    let Some((key, _)) = token.split_once('=') else {
        return false;
    };
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !key.starts_with(|c: char| c.is_ascii_digit())
}

/// Skips env assignments and wrappers (`command`, `time`, `nohup`, `env`,
/// `nice`, `timeout`) returning the wrapped command token index.
#[must_use]
pub fn strip_command_wrappers(tokens: &[String]) -> usize {
    let mut idx = 0usize;
    while idx < tokens.len() && is_env_assignment(&tokens[idx]) {
        idx += 1;
    }
    while idx < tokens.len() {
        let lower = tokens[idx].to_ascii_lowercase();
        let bin = Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&lower);
        match bin {
            "command" | "time" | "nohup" => idx += 1,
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
                    let attached = !name.starts_with("--")
                        && name.len() > 2
                        && (name.starts_with("-k") || name.starts_with("-s"));
                    idx += if needs_val && !has_inline && !attached && idx + 1 < tokens.len() {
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
        while idx < tokens.len() && is_env_assignment(&tokens[idx]) {
            idx += 1;
        }
    }
    idx
}

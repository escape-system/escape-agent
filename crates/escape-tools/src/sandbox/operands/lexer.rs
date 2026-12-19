//! Heredoc stripping, nested-script extraction, clause splitting and tokenizing.
#![allow(clippy::too_many_lines)] // argv/wrapper analysis is branchy by nature.

use super::{RedirKind, Token};

pub(super) fn strip_heredocs(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut pending: Option<String> = None;
    for line in command.lines() {
        if let Some(delim) = &pending {
            if line.trim() == delim.as_str() {
                pending = None;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if let Some(delim) = find_heredoc_delimiter(line) {
            pending = Some(delim);
        }
    }
    out
}

fn find_heredoc_delimiter(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if in_single || in_double {
            i += 1;
            continue;
        }
        if b == b'<' && i + 1 < bytes.len() && bytes[i + 1] == b'<' {
            if i + 2 < bytes.len() && bytes[i + 2] == b'<' {
                i += 3;
                continue;
            }
            let mut j = i + 2;
            if j < bytes.len() && bytes[j] == b'-' {
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let start = j;
            while j < bytes.len()
                && !bytes[j].is_ascii_whitespace()
                && !matches!(bytes[j], b';' | b'&' | b'|' | b')' | b'(')
            {
                j += 1;
            }
            let raw = &line[start..j];
            let delim = raw
                .trim_matches(['\'', '"'])
                .trim_start_matches('\\')
                .to_owned();
            if !delim.is_empty() {
                return Some(delim);
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

/// Replaces `$(...)` and backtick substitutions with a benign token and returns
/// their inner scripts for recursive scanning.
pub(super) fn extract_nested_scripts(command: &str) -> (String, Vec<String>) {
    let chars: Vec<char> = command.chars().collect();
    let mut outer = String::with_capacity(command.len());
    let mut nested = Vec::new();
    let mut i = 0usize;
    let mut in_single = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            in_single = !in_single;
            outer.push(ch);
            i += 1;
            continue;
        }
        if in_single {
            outer.push(ch);
            i += 1;
            continue;
        }
        if ch == '\\' {
            outer.push(ch);
            if let Some(next) = chars.get(i + 1) {
                outer.push(*next);
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if ch == '$' && chars.get(i + 1) == Some(&'(') && chars.get(i + 2) != Some(&'(') {
            let mut depth = 1usize;
            let mut j = i + 2;
            let mut inner = String::new();
            let mut in_s = false;
            let mut in_d = false;
            let mut esc = false;
            while j < chars.len() {
                let c = chars[j];
                if esc {
                    inner.push(c);
                    esc = false;
                    j += 1;
                    continue;
                }
                if c == '\\' && !in_s {
                    esc = true;
                    inner.push(c);
                    j += 1;
                    continue;
                }
                if c == '\'' && !in_d {
                    in_s = !in_s;
                    inner.push(c);
                    j += 1;
                    continue;
                }
                if c == '"' && !in_s {
                    in_d = !in_d;
                    inner.push(c);
                    j += 1;
                    continue;
                }
                if !in_s && !in_d {
                    if c == '(' {
                        depth += 1;
                    } else if c == ')' {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                }
                inner.push(c);
                j += 1;
            }
            if !inner.is_empty() {
                nested.push(inner);
            }
            outer.push_str(" __subst__ ");
            i = j;
            continue;
        }
        if ch == '`' {
            let mut j = i + 1;
            let mut inner = String::new();
            while j < chars.len() && chars[j] != '`' {
                inner.push(chars[j]);
                j += 1;
            }
            if !inner.is_empty() {
                nested.push(inner);
            }
            outer.push_str(" __subst__ ");
            i = if j < chars.len() { j + 1 } else { j };
            continue;
        }
        outer.push(ch);
        i += 1;
    }
    (outer, nested)
}

pub(super) fn split_clauses(cmd: &str) -> Vec<&str> {
    let bytes = cmd.as_bytes();
    let mut clauses = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if in_single || in_double {
            i += 1;
            continue;
        }
        match b {
            b';' | b'\n' | b'(' | b')' => {
                clauses.push(&cmd[start..i]);
                i += 1;
                start = i;
            }
            b'|' => {
                clauses.push(&cmd[start..i]);
                if i + 1 < bytes.len() && matches!(bytes[i + 1], b'|' | b'&') {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
            }
            b'&' => {
                let next = bytes.get(i + 1).copied();
                let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
                if next == Some(b'&') {
                    clauses.push(&cmd[start..i]);
                    i += 2;
                    start = i;
                } else if next == Some(b'>') || matches!(prev, Some(b'>' | b'<')) {
                    i += 1;
                } else {
                    clauses.push(&cmd[start..i]);
                    i += 1;
                    start = i;
                }
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        clauses.push(&cmd[start..]);
    }
    clauses
}

fn flush_word(tokens: &mut Vec<Token>, current: &mut String, has_word: &mut bool) {
    if *has_word || !current.is_empty() {
        tokens.push(Token::Word(std::mem::take(current)));
    }
    current.clear();
    *has_word = false;
}

fn take_fd_prefix(tokens: &mut Vec<Token>, current: &mut String, has_word: &mut bool) {
    if !current.is_empty() && current.chars().all(|ch| ch.is_ascii_digit()) {
        current.clear();
        *has_word = false;
    } else {
        flush_word(tokens, current, has_word);
    }
}

/// Characters a POSIX backslash removes outside quotes. Any other character
/// after `\` keeps the backslash so Windows paths (`C:\Users\u\.ssh\...`)
/// survive tokenization and remain visible to the secret guard.
fn is_shell_escapable(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\r'
            | '\n'
            | '\''
            | '"'
            | '\\'
            | '$'
            | '`'
            | '&'
            | '|'
            | ';'
            | '>'
            | '<'
            | '('
            | ')'
            | '*'
            | '?'
            | '['
            | ']'
            | '#'
            | '!'
            | '~'
    )
}

pub(super) fn tokenize_clause(clause: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_word = false;
    let mut chars = clause.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ' ' | '\t' | '\r' => flush_word(&mut tokens, &mut current, &mut has_word),
            '\'' => {
                has_word = true;
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        break;
                    }
                    current.push(inner);
                }
            }
            '"' => {
                has_word = true;
                while let Some(inner) = chars.next() {
                    match inner {
                        '"' => break,
                        '\\' => match chars.peek().copied() {
                            Some('\n') => {
                                chars.next();
                            }
                            Some(next) if matches!(next, '$' | '`' | '"' | '\\') => {
                                chars.next();
                                current.push(next);
                            }
                            _ => current.push('\\'),
                        },
                        _ => current.push(inner),
                    }
                }
            }
            '\\' => {
                has_word = true;
                match chars.peek().copied() {
                    Some('\n') => {
                        chars.next();
                    }
                    Some(next) if is_shell_escapable(next) => {
                        chars.next();
                        current.push(next);
                    }
                    _ => current.push('\\'),
                }
            }
            '#' if !has_word && current.is_empty() => break,
            '>' => {
                take_fd_prefix(&mut tokens, &mut current, &mut has_word);
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                tokens.push(Token::Redir(RedirKind::Other));
            }
            '<' => {
                take_fd_prefix(&mut tokens, &mut current, &mut has_word);
                let kind = match chars.peek() {
                    Some(&'<') => {
                        chars.next();
                        if chars.peek() == Some(&'<') {
                            chars.next();
                            RedirKind::HereString
                        } else {
                            RedirKind::Heredoc
                        }
                    }
                    Some(&'>') => {
                        chars.next();
                        RedirKind::Other
                    }
                    _ => RedirKind::Other,
                };
                tokens.push(Token::Redir(kind));
            }
            '&' if chars.peek() == Some(&'>') => {
                flush_word(&mut tokens, &mut current, &mut has_word);
                chars.next();
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                tokens.push(Token::Redir(RedirKind::Other));
            }
            _ => {
                has_word = true;
                current.push(ch);
            }
        }
    }
    flush_word(&mut tokens, &mut current, &mut has_word);
    tokens
}

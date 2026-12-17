//! Shell command operand extraction for the pre-tool secret guard.
//!
//! Inspects only file-operand positions: argv path arguments, redirection
//! targets and path globs in operand positions. Prompts, echo strings, regex
//! patterns (for `grep`, `sed`, `awk`, `find -name`, ...) and heredoc bodies
//! are never treated as file operands (`docs/34-mission-runtime.md` §4.1).

#![allow(clippy::too_many_lines)] // argv/wrapper analysis is branchy by nature.

use super::protection::{protected_glob_operand, protected_path_operand};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirKind {
    Heredoc,
    HereString,
    Other,
}

#[derive(Debug)]
enum Token {
    Word(String),
    Redir(RedirKind),
}

type Hit = Option<(String, &'static str)>;

/// Scans a shell command string for protected file operands.
pub(crate) fn scan_shell_command(command: &str) -> Hit {
    let stripped = strip_heredocs(command);
    let (outer, nested_scripts) = extract_nested_scripts(&stripped);
    for nested in nested_scripts {
        if let Some(hit) = scan_shell_command(&nested) {
            return Some(hit);
        }
    }
    for clause in split_clauses(&outer) {
        if let Some(hit) = scan_clause(clause) {
            return Some(hit);
        }
    }
    None
}

fn strip_heredocs(command: &str) -> String {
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
fn extract_nested_scripts(command: &str) -> (String, Vec<String>) {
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

fn split_clauses(cmd: &str) -> Vec<&str> {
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

fn tokenize_clause(clause: &str) -> Vec<Token> {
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
                        '\\' => {
                            if let Some(escaped) = chars.next()
                                && escaped != '\n'
                            {
                                current.push(escaped);
                            }
                        }
                        _ => current.push(inner),
                    }
                }
            }
            '\\' => {
                has_word = true;
                if let Some(escaped) = chars.next()
                    && escaped != '\n'
                {
                    current.push(escaped);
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

fn scan_clause(clause: &str) -> Hit {
    let tokens = tokenize_clause(clause);
    let mut words: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Redir(kind) => {
                if let Some(Token::Word(target)) = tokens.get(i + 1) {
                    let skip_target = matches!(kind, RedirKind::Heredoc | RedirKind::HereString);
                    if !skip_target
                        && !target.starts_with('&')
                        && let Some(hit) = check_operand(target)
                    {
                        return Some(hit);
                    }
                    i += 2;
                    continue;
                }
                i += 1;
            }
            Token::Word(word) => {
                words.push(word.clone());
                i += 1;
            }
        }
    }
    scan_words(&words)
}

fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn command_basename(word: &str) -> String {
    let trimmed = word.rsplit('/').next().unwrap_or(word);
    trimmed.trim_end_matches(".exe").to_ascii_lowercase()
}

fn file_url_path(word: &str) -> Option<String> {
    let idx = word.find("://")?;
    if !word[..idx].eq_ignore_ascii_case("file") {
        return None;
    }
    let rest = &word[idx + 3..];
    if rest.starts_with('/') {
        return Some(rest.to_owned());
    }
    let slash = rest.find('/')?;
    Some(rest[slash..].to_owned())
}

fn has_url_scheme(word: &str) -> bool {
    let Some(idx) = word.find("://") else {
        return false;
    };
    let scheme = &word[..idx];
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

fn check_operand(word: &str) -> Hit {
    let trimmed = word.trim();
    if trimmed.is_empty() || trimmed == "-" || trimmed == "--" {
        return None;
    }
    if let Some(path) = file_url_path(trimmed) {
        if let Some(marker) = protected_path_operand(&path) {
            return Some((path, marker));
        }
        return None;
    }
    if has_url_scheme(trimmed) {
        return None;
    }
    if let Some(marker) = protected_path_operand(trimmed) {
        return Some((trimmed.to_owned(), marker));
    }
    None
}

fn check_word(word: &str) -> Hit {
    if word.starts_with('-') {
        if let Some((_, rhs)) = word.split_once('=')
            && !rhs.is_empty()
        {
            return check_operand(rhs);
        }
        return None;
    }
    check_operand(word)
}

fn generic_scan_args(args: &[String]) -> Hit {
    for word in args {
        if is_assignment(word) {
            continue;
        }
        if let Some(hit) = check_word(word) {
            return Some(hit);
        }
    }
    None
}

fn skip_wrapper(words: &[String], mut idx: usize, value_opts: &[&str]) -> usize {
    while idx < words.len() {
        let word = words[idx].as_str();
        if word == "--" {
            return idx + 1;
        }
        if value_opts.contains(&word) {
            idx += 2;
            continue;
        }
        if word.starts_with('-') {
            idx += 1;
            continue;
        }
        break;
    }
    idx
}

fn scan_words(words: &[String]) -> Hit {
    if words.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    while idx < words.len() && is_assignment(&words[idx]) {
        idx += 1;
    }
    loop {
        if idx >= words.len() {
            return None;
        }
        let base = command_basename(&words[idx]);
        match base.as_str() {
            "sudo" | "doas" => {
                idx = skip_wrapper(
                    words,
                    idx + 1,
                    &["-u", "-g", "-p", "-C", "-h", "-U", "-r", "-t", "-D"],
                );
            }
            "env" => {
                idx += 1;
                while idx < words.len() {
                    let word = words[idx].as_str();
                    if word == "--" {
                        idx += 1;
                        break;
                    }
                    if matches!(word, "-u" | "-C" | "--unset" | "--chdir") {
                        idx += 2;
                        continue;
                    }
                    if word.starts_with('-') || is_assignment(word) {
                        idx += 1;
                        continue;
                    }
                    break;
                }
            }
            "nice" => {
                idx += 1;
                while idx < words.len() {
                    let word = words[idx].as_str();
                    if matches!(word, "-n" | "--adjustment") {
                        idx += 2;
                        continue;
                    }
                    if word.starts_with('-')
                        || word
                            .chars()
                            .all(|ch| ch.is_ascii_digit() || matches!(ch, '-' | '+'))
                    {
                        idx += 1;
                        continue;
                    }
                    break;
                }
            }
            "timeout" => {
                idx = skip_wrapper(words, idx + 1, &["-s", "-k", "--signal", "--kill-after"]);
                if idx < words.len() {
                    idx += 1;
                }
            }
            "nohup" | "command" | "time" | "setsid" | "unbuffer" | "builtin" => {
                idx += 1;
                while idx < words.len() && words[idx].starts_with('-') {
                    if words[idx] == "--" {
                        idx += 1;
                        break;
                    }
                    idx += 1;
                }
            }
            "stdbuf" => {
                idx += 1;
                while idx < words.len() && words[idx].starts_with('-') {
                    if matches!(words[idx].as_str(), "-i" | "-o" | "-e") {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
            }
            "ionice" => {
                idx += 1;
                while idx < words.len() && words[idx].starts_with('-') {
                    if matches!(words[idx].as_str(), "-c" | "-n" | "-p") {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
            }
            "flock" => {
                idx += 1;
                while idx < words.len() {
                    let word = words[idx].as_str();
                    if word == "--" {
                        idx += 1;
                        break;
                    }
                    if matches!(word, "-w" | "-E") {
                        idx += 2;
                        continue;
                    }
                    if matches!(word, "-c" | "--command") {
                        if let Some(script) = words.get(idx + 1)
                            && let Some(hit) = scan_shell_command(script)
                        {
                            return Some(hit);
                        }
                        idx += 2;
                        continue;
                    }
                    if word.starts_with('-') {
                        idx += 1;
                        continue;
                    }
                    break;
                }
                if idx < words.len() {
                    if let Some(hit) = check_operand(&words[idx]) {
                        return Some(hit);
                    }
                    idx += 1;
                }
            }
            "xargs" => {
                idx += 1;
                while idx < words.len() {
                    let word = words[idx].as_str();
                    if word == "--" {
                        idx += 1;
                        break;
                    }
                    if matches!(
                        word,
                        "-n" | "-I" | "-P" | "-d" | "-E" | "-L" | "-s" | "-a" | "-R" | "-e"
                    ) {
                        idx += 2;
                        continue;
                    }
                    if word.starts_with('-') {
                        idx += 1;
                        continue;
                    }
                    break;
                }
                if idx >= words.len() {
                    return None;
                }
                return scan_words(&words[idx..]);
            }
            "bash" | "sh" | "zsh" | "dash" | "ksh" | "ash" | "mksh" => {
                let mut j = idx + 1;
                let mut script: Option<&String> = None;
                while j < words.len() {
                    let word = words[j].as_str();
                    if word == "--" {
                        j += 1;
                        break;
                    }
                    if word == "-c" {
                        script = words.get(j + 1);
                        j += 2;
                        continue;
                    }
                    if word.starts_with('-') && !word.starts_with("--") {
                        if word.len() > 1 && word[1..].chars().any(|ch| ch == 'c') {
                            script = words.get(j + 1);
                            j += 2;
                            continue;
                        }
                        if matches!(word, "-o" | "+o") {
                            j += 2;
                            continue;
                        }
                        j += 1;
                        continue;
                    }
                    break;
                }
                if let Some(script) = script
                    && let Some(hit) = scan_shell_command(script)
                {
                    return Some(hit);
                }
                for word in &words[j.min(words.len())..] {
                    if word.starts_with('-') && word != "-" {
                        continue;
                    }
                    if let Some(hit) = check_operand(word) {
                        return Some(hit);
                    }
                }
                return None;
            }
            "eval" => {
                let script = words[idx + 1..].join(" ");
                return scan_shell_command(&script);
            }
            _ => break,
        }
    }
    if idx >= words.len() {
        return None;
    }
    if let Some(hit) = check_operand(&words[idx]) {
        return Some(hit);
    }
    let cmd = command_basename(&words[idx]);
    let args = &words[idx + 1..];
    match cmd.as_str() {
        "echo" | "printf" | "true" | "false" | ":" | "sleep" | "logger" => None,
        "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" => scan_grep_args(args),
        "find" => scan_find_args(args),
        "fd" | "fdfind" => scan_fd_args(args),
        "sed" => scan_sed_args(args),
        "awk" | "gawk" | "mawk" | "nawk" => scan_awk_args(args),
        "git" => scan_git_args(args),
        "curl" => scan_curl_args(args),
        "wget" => scan_wget_args(args),
        "python" | "python3" | "py" | "node" | "nodejs" | "perl" | "ruby" => {
            scan_interpreter_args(args)
        }
        _ => generic_scan_args(args),
    }
}

fn scan_grep_args(args: &[String]) -> Hit {
    let mut explicit_pattern = false;
    let mut end_opts = false;
    let mut positionals: Vec<&String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if !end_opts && w == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && w.starts_with('-') && w.len() > 1 {
            if let Some((opt, val)) = w.split_once('=') {
                match opt {
                    "--regexp" => explicit_pattern = true,
                    "--file" => {
                        explicit_pattern = true;
                        if let Some(hit) = check_operand(val) {
                            return Some(hit);
                        }
                    }
                    "--include" | "--glob" | "--exclude" | "--exclude-dir" | "--iglob" => {
                        if let Some(marker) = protected_glob_operand(val) {
                            return Some((val.to_owned(), marker));
                        }
                    }
                    _ => {
                        if let Some(hit) = check_operand(val) {
                            return Some(hit);
                        }
                    }
                }
                i += 1;
                continue;
            }
            match w {
                "--regexp" | "-e" => {
                    explicit_pattern = true;
                    i += 2;
                    continue;
                }
                "--file" | "-f" => {
                    explicit_pattern = true;
                    if let Some(val) = args.get(i + 1)
                        && let Some(hit) = check_operand(val)
                    {
                        return Some(hit);
                    }
                    i += 2;
                    continue;
                }
                "--include" | "--glob" | "--exclude" | "--exclude-dir" | "--iglob" | "-g" => {
                    if let Some(val) = args.get(i + 1)
                        && let Some(marker) = protected_glob_operand(val)
                    {
                        return Some((val.clone(), marker));
                    }
                    i += 2;
                    continue;
                }
                "-m" | "-A" | "-B" | "-C" | "--max-count" | "--after-context"
                | "--before-context" | "--context" | "-t" | "--type" | "-T" | "--type-not"
                | "-M" | "--max-columns" => {
                    i += 2;
                    continue;
                }
                _ => {
                    if w.starts_with("-e") && w.len() > 2 {
                        explicit_pattern = true;
                        i += 1;
                        continue;
                    }
                    if w.starts_with("-f") && w.len() > 2 {
                        explicit_pattern = true;
                        let path = &w[2..];
                        if let Some(hit) = check_operand(path) {
                            return Some(hit);
                        }
                        i += 1;
                        continue;
                    }
                    if w.starts_with("-g") && w.len() > 2 {
                        let pat = &w[2..];
                        if let Some(marker) = protected_glob_operand(pat) {
                            return Some((pat.to_owned(), marker));
                        }
                        i += 1;
                        continue;
                    }
                    i += 1;
                    continue;
                }
            }
        }
        positionals.push(word);
        i += 1;
    }
    let skip = usize::from(!explicit_pattern && !positionals.is_empty());
    for word in positionals.into_iter().skip(skip) {
        if let Some(hit) = check_operand(word) {
            return Some(hit);
        }
    }
    None
}

fn scan_find_args(args: &[String]) -> Hit {
    let mut i = 0usize;
    while i < args.len() {
        let word = args[i].as_str();
        if matches!(word, "-exec" | "-execdir" | "-ok" | "-okdir") {
            let mut j = i + 1;
            let mut cmd_words: Vec<String> = Vec::new();
            while j < args.len() && args[j] != ";" && args[j] != "+" {
                cmd_words.push(args[j].clone());
                j += 1;
            }
            if let Some(hit) = scan_words(&cmd_words) {
                return Some(hit);
            }
            i = if j < args.len() { j + 1 } else { j };
            continue;
        }
        if matches!(
            word,
            "-name"
                | "-iname"
                | "-path"
                | "-ipath"
                | "-wholename"
                | "-iwholename"
                | "-regex"
                | "-iregex"
                | "-lname"
                | "-ilname"
        ) {
            if let Some(pat) = args.get(i + 1)
                && let Some(marker) = protected_glob_operand(pat)
            {
                return Some((pat.clone(), marker));
            }
            i += 2;
            continue;
        }
        if matches!(word, "-newer" | "-anewer" | "-cnewer") {
            if let Some(path) = args.get(i + 1)
                && let Some(hit) = check_operand(path)
            {
                return Some(hit);
            }
            i += 2;
            continue;
        }
        if word == "-fprintf" {
            if let Some(path) = args.get(i + 1)
                && let Some(hit) = check_operand(path)
            {
                return Some(hit);
            }
            i += 3;
            continue;
        }
        if matches!(
            word,
            "-type"
                | "-maxdepth"
                | "-mindepth"
                | "-size"
                | "-mtime"
                | "-atime"
                | "-ctime"
                | "-mmin"
                | "-amin"
                | "-cmin"
                | "-user"
                | "-group"
                | "-perm"
                | "-printf"
                | "-regextype"
        ) {
            i += 2;
            continue;
        }
        if word.starts_with('-') {
            i += 1;
            continue;
        }
        if let Some(hit) = check_word(word) {
            return Some(hit);
        }
        i += 1;
    }
    None
}

fn scan_fd_args(args: &[String]) -> Hit {
    let mut pattern_seen = false;
    let mut end_opts = false;
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if !end_opts && w == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && w.starts_with('-') && w.len() > 1 {
            if let Some((opt, val)) = w.split_once('=') {
                if matches!(opt, "--glob" | "--exclude") {
                    if let Some(marker) = protected_glob_operand(val) {
                        return Some((val.to_owned(), marker));
                    }
                } else if matches!(
                    opt,
                    "--color" | "--max-depth" | "--type" | "--extension" | "--threads"
                ) {
                    // option value, not a file operand
                } else if let Some(hit) = check_operand(val) {
                    return Some(hit);
                }
                i += 1;
                continue;
            }
            match w {
                "-g" | "--glob" | "-E" | "--exclude" => {
                    if let Some(val) = args.get(i + 1)
                        && let Some(marker) = protected_glob_operand(val)
                    {
                        return Some((val.clone(), marker));
                    }
                    i += 2;
                    continue;
                }
                "-t" | "--type" | "-e" | "--extension" | "-d" | "--max-depth" | "--threads"
                | "--color" | "-o" | "--owner" | "-S" | "--size" | "--changed-within"
                | "--changed-before" | "--base-directory" => {
                    i += 2;
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
        }
        if !pattern_seen {
            pattern_seen = true;
            i += 1;
            continue;
        }
        if let Some(hit) = check_operand(w) {
            return Some(hit);
        }
        i += 1;
    }
    None
}

fn scan_sed_args(args: &[String]) -> Hit {
    let mut script_given = false;
    let mut end_opts = false;
    let mut positionals: Vec<&String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if !end_opts && w == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && w.starts_with('-') && w.len() > 1 {
            if let Some((opt, val)) = w.split_once('=') {
                if matches!(opt, "--expression" | "--file") {
                    script_given = true;
                    if opt == "--file"
                        && let Some(hit) = check_operand(val)
                    {
                        return Some(hit);
                    }
                } else if let Some(hit) = check_operand(val) {
                    return Some(hit);
                }
                i += 1;
                continue;
            }
            match w {
                "-e" | "--expression" => {
                    script_given = true;
                    i += 2;
                    continue;
                }
                "-f" | "--file" => {
                    script_given = true;
                    if let Some(val) = args.get(i + 1)
                        && let Some(hit) = check_operand(val)
                    {
                        return Some(hit);
                    }
                    i += 2;
                    continue;
                }
                _ => {}
            }
            if w.starts_with("-e") && w.len() > 2 {
                script_given = true;
                i += 1;
                continue;
            }
            if w.starts_with("-f") && w.len() > 2 {
                script_given = true;
                let path = &w[2..];
                if let Some(hit) = check_operand(path) {
                    return Some(hit);
                }
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(word);
        i += 1;
    }
    let skip = usize::from(!script_given && !positionals.is_empty());
    for word in positionals.into_iter().skip(skip) {
        if let Some(hit) = check_operand(word) {
            return Some(hit);
        }
    }
    None
}

fn scan_awk_args(args: &[String]) -> Hit {
    let mut script_given = false;
    let mut end_opts = false;
    let mut positionals: Vec<&String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if !end_opts && w == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && w.starts_with('-') && w.len() > 1 {
            if let Some((opt, val)) = w.split_once('=') {
                if opt == "--file" {
                    script_given = true;
                    if let Some(hit) = check_operand(val) {
                        return Some(hit);
                    }
                } else if matches!(opt, "--field-separator" | "--assign") {
                    // option value, not a file operand
                } else if let Some(hit) = check_operand(val) {
                    return Some(hit);
                }
                i += 1;
                continue;
            }
            match w {
                "-f" | "--file" => {
                    script_given = true;
                    if let Some(val) = args.get(i + 1)
                        && let Some(hit) = check_operand(val)
                    {
                        return Some(hit);
                    }
                    i += 2;
                    continue;
                }
                "-F" | "--field-separator" | "-v" | "--assign" => {
                    i += 2;
                    continue;
                }
                _ => {}
            }
            if w.starts_with("-f") && w.len() > 2 {
                script_given = true;
                let path = &w[2..];
                if let Some(hit) = check_operand(path) {
                    return Some(hit);
                }
                i += 1;
                continue;
            }
            if (w.starts_with("-F") || w.starts_with("-v")) && w.len() > 2 {
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(word);
        i += 1;
    }
    let skip = usize::from(!script_given && !positionals.is_empty());
    for word in positionals.into_iter().skip(skip) {
        if let Some(hit) = check_operand(word) {
            return Some(hit);
        }
    }
    None
}

fn git_option_skips_next(word: &str) -> bool {
    if matches!(
        word,
        "-m" | "--message"
            | "--grep"
            | "--author"
            | "--committer"
            | "-S"
            | "-G"
            | "--format"
            | "--pretty"
            | "--date"
            | "--subject"
            | "--body"
            | "--trailer"
    ) {
        return true;
    }
    if word.starts_with('-') && !word.starts_with("--") && word.len() > 1 {
        let cluster = &word[1..];
        return cluster.ends_with('m');
    }
    false
}

fn scan_git_args(args: &[String]) -> Hit {
    let mut i = 0usize;
    let mut subcommand: Option<String> = None;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if subcommand.is_none() {
            if w == "--" {
                i += 1;
                continue;
            }
            if w.starts_with('-') {
                if git_option_skips_next(w) {
                    i += 2;
                    continue;
                }
                if let Some((opt, val)) = w.split_once('=') {
                    if matches!(
                        opt,
                        "--grep"
                            | "--author"
                            | "--committer"
                            | "--format"
                            | "--pretty"
                            | "--message"
                    ) {
                        i += 1;
                        continue;
                    }
                    if let Some(hit) = check_operand(val) {
                        return Some(hit);
                    }
                    i += 1;
                    continue;
                }
                if matches!(w, "-F" | "--file" | "-C" | "--git-dir" | "--work-tree") {
                    if let Some(val) = args.get(i + 1)
                        && let Some(hit) = check_operand(val)
                    {
                        return Some(hit);
                    }
                    i += 2;
                    continue;
                }
                if matches!(w, "--no-pager" | "--paginate" | "-P" | "-p") {
                    i += 1;
                    continue;
                }
                if matches!(w, "-c" | "--config-env") {
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            subcommand = Some(w.to_ascii_lowercase());
            i += 1;
            continue;
        }
        if subcommand.as_deref() == Some("grep") {
            return scan_grep_args(&args[i..]);
        }
        if git_option_skips_next(w) {
            i += 2;
            continue;
        }
        if let Some((opt, rhs)) = w.split_once('=')
            && w.starts_with('-')
        {
            if matches!(
                opt,
                "--grep"
                    | "--author"
                    | "--committer"
                    | "--format"
                    | "--pretty"
                    | "--message"
                    | "--date"
                    | "--subject"
                    | "--body"
                    | "--trailer"
            ) {
                i += 1;
                continue;
            }
            if !rhs.is_empty()
                && let Some(hit) = check_operand(rhs)
            {
                return Some(hit);
            }
            i += 1;
            continue;
        }
        if let Some(hit) = check_word(w) {
            return Some(hit);
        }
        i += 1;
    }
    if let Some(sub) = subcommand
        && sub == "grep"
    {
        return None;
    }
    None
}

fn scan_curl_args(args: &[String]) -> Hit {
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if matches!(
            w,
            "-d" | "--data"
                | "--data-raw"
                | "--data-binary"
                | "--data-urlencode"
                | "-H"
                | "--header"
                | "-A"
                | "--user-agent"
                | "-e"
                | "--referer"
                | "-b"
                | "--cookie"
                | "-u"
                | "--user"
                | "-X"
                | "--request"
                | "-F"
                | "--form"
                | "--max-time"
                | "-m"
                | "--connect-timeout"
        ) {
            i += 2;
            continue;
        }
        if let Some((opt, val)) = w.split_once('=')
            && w.starts_with('-')
        {
            if matches!(
                opt,
                "--data"
                    | "--data-raw"
                    | "--data-binary"
                    | "--data-urlencode"
                    | "--header"
                    | "--user-agent"
                    | "--referer"
                    | "--cookie"
                    | "--user"
                    | "--request"
                    | "--form"
            ) {
                i += 1;
                continue;
            }
            if let Some(hit) = check_operand(val) {
                return Some(hit);
            }
            i += 1;
            continue;
        }
        if w.starts_with('-') {
            i += 1;
            continue;
        }
        if let Some(hit) = check_operand(w) {
            return Some(hit);
        }
        i += 1;
    }
    None
}

fn scan_wget_args(args: &[String]) -> Hit {
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if matches!(w, "-O" | "--output-document" | "-P" | "--directory-prefix") {
            if let Some(val) = args.get(i + 1)
                && let Some(hit) = check_operand(val)
            {
                return Some(hit);
            }
            i += 2;
            continue;
        }
        if matches!(
            w,
            "--post-data"
                | "--post-file"
                | "--header"
                | "-U"
                | "--user-agent"
                | "--user"
                | "--password"
        ) {
            i += 2;
            continue;
        }
        if let Some((opt, val)) = w.split_once('=')
            && w.starts_with('-')
        {
            if matches!(
                opt,
                "--post-data" | "--header" | "--user-agent" | "--user" | "--password"
            ) {
                i += 1;
                continue;
            }
            if let Some(hit) = check_operand(val) {
                return Some(hit);
            }
            i += 1;
            continue;
        }
        if w.starts_with('-') {
            i += 1;
            continue;
        }
        if let Some(hit) = check_operand(w) {
            return Some(hit);
        }
        i += 1;
    }
    None
}

fn scan_interpreter_args(args: &[String]) -> Hit {
    let mut i = 0usize;
    while i < args.len() {
        let word = &args[i];
        let w = word.as_str();
        if matches!(
            w,
            "-c" | "-e" | "--eval" | "-m" | "--module" | "-p" | "--print"
        ) {
            i += 2;
            continue;
        }
        if w.starts_with('-') && !w.starts_with("--") && w.len() > 1 {
            // Flags (including attached `-cCODE`/`-eCODE`) skip one token.
            i += 1;
            continue;
        }
        if w.starts_with("--") {
            if let Some((_, rhs)) = w.split_once('=')
                && let Some(hit) = check_operand(rhs)
            {
                return Some(hit);
            }
            i += 1;
            continue;
        }
        if let Some(hit) = check_operand(w) {
            return Some(hit);
        }
        i += 1;
    }
    None
}

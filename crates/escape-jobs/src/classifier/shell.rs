//! Shell tokenization, wrapper skipping, and workspace root resolution.

use std::path::{Path, PathBuf};

pub(super) fn skip_wrappers(tokens: &[String]) -> usize {
    let mut index = 0;
    loop {
        let Some(token) = tokens.get(index) else {
            return index;
        };
        if is_env_assignment(token) {
            index += 1;
            continue;
        }
        match command_name(token).as_str() {
            "if" | "then" | "elif" | "else" | "do" | "eval" | "!" => {
                index += 1;
            }
            "env" => {
                index += 1;
                while let Some(arg) = tokens.get(index) {
                    if matches!(
                        arg.as_str(),
                        "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
                    ) {
                        index += 2;
                    } else if is_env_assignment(arg) || arg.starts_with('-') {
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
            "nice" => {
                index += 1;
                if tokens.get(index).is_some_and(|arg| arg == "-n") {
                    index += 2;
                } else if tokens.get(index).is_some_and(|arg| arg.starts_with('-')) {
                    index += 1;
                }
            }
            "timeout" => {
                index += 1;
                while let Some(arg) = tokens.get(index) {
                    if !arg.starts_with('-') {
                        break;
                    }
                    let needs_val =
                        matches!(arg.as_str(), "-k" | "-s" | "--kill-after" | "--signal");
                    index += if needs_val { 2 } else { 1 };
                }
                if tokens.get(index).is_some() {
                    // Skip timeout duration operand.
                    index += 1;
                }
            }
            "stdbuf" => {
                index += 1;
                while let Some(arg) = tokens.get(index) {
                    if !arg.starts_with('-') {
                        break;
                    }
                    let needs_val = matches!(
                        arg.as_str(),
                        "-i" | "-o" | "-e" | "--input" | "--output" | "--error"
                    );
                    index += if needs_val { 2 } else { 1 };
                }
            }
            "command" | "exec" | "nohup" | "time" => {
                index += 1;
                while tokens.get(index).is_some_and(|arg| arg.starts_with('-')) {
                    index += 1;
                }
            }
            _ => return index,
        }
    }
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

pub(super) fn command_name(token: &str) -> String {
    let base = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .trim_matches(['(', '{', '!', ')', '}'])
        .to_ascii_lowercase();
    for suffix in [".exe", ".cmd", ".bat", ".com"] {
        if let Some(stem) = base.strip_suffix(suffix) {
            return stem.to_owned();
        }
    }
    base
}

/// Splits a command line on hard separators while respecting quotes.
pub(super) fn split_segments(input: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = input.char_indices().peekable();
    while let Some((index, character)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(active) = quote {
            if character == '\\' && active == '"' {
                escaped = true;
            } else if character == active {
                quote = None;
            }
            continue;
        }
        match character {
            '\\' => escaped = true,
            '\'' | '"' => quote = Some(character),
            '\n' | ';' => {
                segments.push(&input[start..index]);
                start = index + character.len_utf8();
            }
            '&' | '|' => {
                if character == '&' {
                    let prev_redir = input[..index].chars().next_back();
                    let next_redir = chars.peek().is_some_and(|(_, next)| *next == '>');
                    if matches!(prev_redir, Some('>' | '<')) || next_redir {
                        continue;
                    }
                }
                let mut end = index + character.len_utf8();
                if chars.peek().is_some_and(|(_, next)| {
                    *next == character || (character == '|' && *next == '&')
                }) && let Some((next_index, next)) = chars.next()
                {
                    end = next_index + next.len_utf8();
                }
                segments.push(&input[start..index]);
                start = end;
            }
            _ => {}
        }
    }
    segments.push(&input[start..]);
    segments
}

/// Strips a leading inline shell function header such as `run() { ...` or
/// `function run { ...`, and trims a single trailing `}` if left unmatched.
pub(super) fn strip_function_header(segment: &str) -> &str {
    let trimmed = segment.trim();
    let without_kw = trimmed
        .strip_prefix("function ")
        .map_or(trimmed, str::trim_start);
    if let Some((name, rest)) = without_kw.split_once('{') {
        let name = name.trim();
        let ident = name.strip_suffix("()").map_or(name, str::trim);
        let has_parens = name.ends_with("()");
        let kw_form = trimmed.starts_with("function ");
        if (has_parens || kw_form) && is_shell_ident(ident) {
            let body = rest.trim();
            return body
                .strip_suffix('}')
                .map_or(body, |inner| inner.trim_end());
        }
    }
    trimmed
}

fn is_shell_ident(word: &str) -> bool {
    let mut bytes = word.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

/// Extracts executable `$(...)` command substitution bodies, skipping single-quoted
/// literals so strings like `echo '$(cargo test)'` are ignored while unquoted and
/// double-quoted substitutions like `out=$(cargo test)` are inspected.
pub(super) fn command_substitutions(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut single_quote = false;
    let mut double_quote = false;
    let mut escaped = false;
    let mut chars = input.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if single_quote {
            if ch == '\'' {
                single_quote = false;
            }
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' if !double_quote => single_quote = true,
            '"' => double_quote = !double_quote,
            '$' if chars.peek().is_some_and(|(_, next)| *next == '(') => {
                chars.next();
                let inner_start = idx + 2;
                if let Some(end) = find_matching_paren(input, inner_start) {
                    out.push(&input[inner_start..end]);
                    // Advance iterator past the matched substitution to avoid double scanning.
                    while chars.peek().is_some_and(|(next_idx, _)| *next_idx <= end) {
                        chars.next();
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn find_matching_paren(input: &str, start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut single_quote = false;
    let mut double_quote = false;
    let mut escaped = false;
    for (offset, ch) in input.get(start..)?.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if single_quote {
            if ch == '\'' {
                single_quote = false;
            }
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '\'' if !double_quote => single_quote = true,
            '"' => double_quote = !double_quote,
            '(' if !double_quote => depth += 1,
            ')' if !double_quote => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Separates heredoc bodies from top-level shell code. Bodies are returned only when
/// the opener writes a `.sh` script or pipes into a POSIX shell interpreter; data
/// heredocs (such as `cat >> file.rs <<'EOF'` or `python3 - <<'PY'`) are dropped so
/// comments and string literals never trigger false build-lane matches.
pub(super) fn split_shell_heredocs(input: &str) -> (String, Vec<String>) {
    if !input.contains("<<") {
        return (input.to_owned(), Vec::new());
    }
    let lines: Vec<&str> = input.lines().collect();
    let mut main_lines = Vec::with_capacity(lines.len());
    let mut shell_bodies = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        main_lines.push(line);
        if let Some((delim, strip_tabs)) = parse_heredoc_opener(line) {
            let is_shell_body = heredoc_targets_shell(line);
            let mut body_lines = Vec::new();
            i += 1;
            while i < lines.len() {
                let candidate = lines[i];
                let trimmed = if strip_tabs {
                    candidate.trim_start_matches('\t')
                } else {
                    candidate
                };
                if trimmed == delim {
                    i += 1;
                    break;
                }
                if is_shell_body {
                    body_lines.push(candidate);
                }
                i += 1;
            }
            if is_shell_body && !body_lines.is_empty() {
                shell_bodies.push(body_lines.join("\n"));
            }
            continue;
        }
        i += 1;
    }
    (main_lines.join("\n"), shell_bodies)
}

fn parse_heredoc_opener(line: &str) -> Option<(&str, bool)> {
    let mut single_quote = false;
    let mut double_quote = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if single_quote {
            if b == b'\'' {
                single_quote = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'\'' if !double_quote => single_quote = true,
            b'"' => double_quote = !double_quote,
            b'<' if !double_quote && bytes.get(i + 1) == Some(&b'<') => {
                // Ignore here-strings (`<<<`).
                if bytes.get(i + 2) == Some(&b'<') {
                    i += 3;
                    continue;
                }
                let mut pos = i + 2;
                let strip_tabs = bytes.get(pos) == Some(&b'-');
                if strip_tabs {
                    pos += 1;
                }
                while bytes.get(pos).is_some_and(|c| *c == b' ' || *c == b'\t') {
                    pos += 1;
                }
                let rest = line.get(pos..)?;
                let delim = if let Some(after) = rest.strip_prefix('\'') {
                    after.split('\'').next()?
                } else if let Some(after) = rest.strip_prefix('"') {
                    after.split('"').next()?
                } else {
                    rest.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | ')'))
                        .next()?
                };
                if is_shell_ident(delim) {
                    return Some((delim, strip_tabs));
                }
                i = pos;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn heredoc_targets_shell(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let before_heredoc = lower.split("<<").next().unwrap_or(&lower);
    let tokens: Vec<&str> = before_heredoc
        .split(|c: char| c.is_whitespace() || matches!(c, '>' | ';' | '&'))
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.iter().any(|t| {
        Path::new(t.trim_matches(['\'', '"']))
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sh"))
    }) {
        return true;
    }
    lower.split('|').skip(1).any(|stage| {
        stage
            .split_whitespace()
            .next()
            .is_some_and(|cmd| matches!(command_name(cmd).as_str(), "sh" | "bash" | "zsh" | "dash"))
    })
}

pub(super) fn canonical_or_self(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn cargo_workspace(cwd: &Path) -> PathBuf {
    let start = canonical_or_self(cwd);
    let mut package_root = None;
    for directory in start.ancestors() {
        let manifest = directory.join("Cargo.toml");
        if manifest.is_file() {
            if package_root.is_none() {
                package_root = Some(directory.to_path_buf());
            }
            if manifest_declares_workspace(&manifest) {
                return directory.to_path_buf();
            }
        }
    }
    package_root.unwrap_or(start)
}

pub(super) fn node_workspace(cwd: &Path) -> PathBuf {
    let start = canonical_or_self(cwd);
    for directory in start.ancestors() {
        if directory.join("package.json").is_file() {
            return directory.to_path_buf();
        }
    }
    start
}

fn manifest_declares_workspace(manifest: &Path) -> bool {
    std::fs::read_to_string(manifest).is_ok_and(|text| {
        text.lines().any(|line| {
            let line = line.trim();
            line.starts_with("[workspace]") || line.starts_with("[workspace.")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::split_segments;

    #[test]
    fn redirection_ampersands_do_not_split_segments() {
        assert_eq!(split_segments("cargo test 2>&1"), vec!["cargo test 2>&1"]);
        assert_eq!(
            split_segments("echo ok &>out <&0 && npm test 2>&1 |& tee log"),
            vec!["echo ok &>out <&0 ", " npm test 2>&1 ", " tee log"]
        );
    }
}

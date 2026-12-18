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

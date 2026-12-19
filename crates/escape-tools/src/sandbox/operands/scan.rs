//! Clause/word/operand scanning, wrapper unwrapping and generic argv handling.
#![allow(clippy::too_many_lines)] // argv/wrapper analysis is branchy by nature.

use crate::sandbox::protection::protected_path_operand;

use super::lexer::tokenize_clause;
use super::network::{scan_curl_args, scan_git_args, scan_interpreter_args, scan_wget_args};
use super::scan_shell_command;
use super::search::{scan_awk_args, scan_fd_args, scan_find_args, scan_grep_args, scan_sed_args};
use super::{Hit, RedirKind, Token};

pub(super) fn scan_clause(clause: &str) -> Hit {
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
    let trimmed = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let lower = trimmed.to_ascii_lowercase();
    lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .unwrap_or(&lower)
        .to_owned()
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

pub(super) fn check_operand(word: &str) -> Hit {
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

pub(super) fn check_word(word: &str) -> Hit {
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

pub(super) fn scan_words(words: &[String]) -> Hit {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_basename_handles_windows_paths_and_extensions() {
        assert_eq!(command_basename(r"C:\Windows\System32\cmd.exe"), "cmd");
        assert_eq!(
            command_basename(r"C:\Program Files\Git\bin\BASH.EXE"),
            "bash"
        );
        assert_eq!(command_basename("grep.cmd"), "grep");
        assert_eq!(command_basename("rm.bat"), "rm");
        assert_eq!(command_basename("/usr/bin/rm"), "rm");
    }

    #[test]
    fn windows_qualified_command_paths_are_recognized_as_wrappers() {
        let hit = scan_words(&[
            r"C:\Program Files\Git\bin\bash.exe".to_owned(),
            "-c".to_owned(),
            "cat ~/.ssh/id_rsa".to_owned(),
        ]);
        assert!(
            hit.is_some(),
            "a Windows-qualified bash.exe -c wrapper must be scanned"
        );
        let hit = scan_words(&[
            r"C:\Windows\System32\cmd.exe".to_owned(),
            "/c".to_owned(),
            r"type %USERPROFILE%\.ssh\id_rsa".to_owned(),
        ]);
        assert!(
            hit.is_some(),
            "a Windows-qualified cmd.exe operand scan must still catch the path"
        );
    }
}

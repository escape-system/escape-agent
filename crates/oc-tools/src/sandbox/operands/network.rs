//! Operand scanners for git/curl/wget and script interpreters.
#![allow(clippy::too_many_lines)] // argv/wrapper analysis is branchy by nature.

use super::Hit;
use super::scan::{check_operand, check_word};
use super::search::scan_grep_args;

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

pub(super) fn scan_git_args(args: &[String]) -> Hit {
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

pub(super) fn scan_curl_args(args: &[String]) -> Hit {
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

pub(super) fn scan_wget_args(args: &[String]) -> Hit {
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

pub(super) fn scan_interpreter_args(args: &[String]) -> Hit {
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

//! Operand scanners for grep/find/fd/sed/awk.
#![allow(clippy::too_many_lines)] // argv/wrapper analysis is branchy by nature.

use crate::sandbox::protection::protected_glob_operand;

use super::Hit;
use super::scan::{check_operand, check_word, scan_words};

pub(super) fn scan_grep_args(args: &[String]) -> Hit {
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

pub(super) fn scan_find_args(args: &[String]) -> Hit {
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

pub(super) fn scan_fd_args(args: &[String]) -> Hit {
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

pub(super) fn scan_sed_args(args: &[String]) -> Hit {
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

pub(super) fn scan_awk_args(args: &[String]) -> Hit {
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

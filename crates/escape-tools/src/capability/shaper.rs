use std::path::Path;

use super::lexer::{strip_command_wrappers, tokenize_shell};

/// Returns true for piped downstream segments that only shape/truncate stdin
/// (`head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`, stdin-only `grep`).
#[must_use]
pub fn is_piped_stream_shaper(segment: &str) -> bool {
    if segment.contains('>')
        || segment.contains('<')
        || segment.contains("$(")
        || segment.contains('`')
    {
        return false;
    }
    let tokens = tokenize_shell(segment);
    let idx = strip_command_wrappers(&tokens);
    let Some(cmd_token) = tokens.get(idx) else {
        return false;
    };
    let raw_cmd = cmd_token.to_ascii_lowercase();
    let cmd = Path::new(&raw_cmd)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&raw_cmd);
    if !matches!(
        cmd,
        "head" | "tail" | "wc" | "sort" | "uniq" | "cut" | "tr" | "grep" | "egrep" | "fgrep"
    ) {
        return false;
    }
    let args = &tokens[idx + 1..];
    if matches!(cmd, "grep" | "egrep" | "fgrep") {
        return grep_filters_stdin_only(args);
    }
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if matches!(
            arg,
            "-n" | "-c" | "-k" | "-t" | "-d" | "-f" | "-s" | "-l" | "-w"
        ) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        if matches!(cmd, "tr" | "cut") && !arg.contains('/') && !Path::new(arg).exists() {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

fn grep_filters_stdin_only(args: &[String]) -> bool {
    let mut pattern_given = false;
    let mut positional = 0usize;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            positional += args.len() - i - 1;
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, inline) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            match name {
                "recursive" | "dereference-recursive" | "file" => return false,
                "directories" => {
                    let value = inline.or_else(|| args.get(i + 1).map(String::as_str));
                    if value == Some("recurse") {
                        return false;
                    }
                    i += if inline.is_some() { 1 } else { 2 };
                    continue;
                }
                "regexp" => {
                    pattern_given = true;
                    i += if inline.is_some() { 1 } else { 2 };
                    continue;
                }
                "max-count" | "after-context" | "before-context" | "context" | "label"
                | "color" | "colour" | "binary-files" | "devices" | "exclude" | "include"
                | "exclude-dir" | "exclude-from" => {
                    i += if inline.is_some() { 1 } else { 2 };
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
        }
        if let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) {
            if cluster.contains(['r', 'R', 'f']) {
                return false;
            }
            let takes_value = cluster.ends_with(['e', 'm', 'A', 'B', 'C', 'd']);
            if takes_value {
                if cluster.ends_with('d') && args.get(i + 1).map(String::as_str) == Some("recurse")
                {
                    return false;
                }
                if cluster.ends_with('e') {
                    pattern_given = true;
                }
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        positional += 1;
        i += 1;
    }
    positional <= usize::from(!pattern_given)
}

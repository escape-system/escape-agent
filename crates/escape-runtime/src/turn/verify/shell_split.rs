use std::path::Path;

use super::{ShellSegment, strip_command_wrappers, strip_inert_heredocs, tokenize_shell};

pub(in crate::turn) fn split_shell_pipeline_segments(command: &str) -> Vec<ShellSegment> {
    let command = strip_inert_heredocs(command);
    let command = command.as_str();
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

/// Returns true when a piped downstream segment only shapes/truncates stdin stream
/// output (`head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`) without touching
/// file operands or shell redirections.
pub(in crate::turn) fn is_piped_stream_shaper(segment: &str) -> bool {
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
        // `cut`/`tr` take delimiter/set strings rather than paths, whereas `head`/`tail`/`wc`/`sort`/`uniq`
        // should never take positional file operands in an exempted stdin pipe filter.
        if matches!(cmd, "tr" | "cut") && !arg.contains('/') && !Path::new(arg).exists() {
            i += 1;
            continue;
        }
        return false;
    }
    true
}

/// `grep`-family filters are stdin stream shapers only when they take a single
/// pattern, no pattern file (`-f`), no recursion (which would search the working
/// directory) and no file operands.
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
            // Short options that consume the next argument when they end the cluster.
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

pub(in crate::turn) fn split_shell_segments(command: &str) -> Vec<String> {
    split_shell_pipeline_segments(command)
        .into_iter()
        .map(|s| s.text)
        .collect()
}

use super::tokenize_shell;

/// Removes the bodies of data-only heredocs (`cat > file <<'EOF' ... EOF`) so the
/// payload is never mistaken for shell commands by permission/verification
/// parsing, and rewrites a pure `cat > path <<EOF` file write to the equivalent
/// `tee path` for rule evaluation (it reads no files, so search-utility denies
/// such as `cat *` do not apply). The command that actually runs is unchanged.
///
/// Bodies are kept verbatim (status quo) when the heredoc feeds a shell or script
/// interpreter, when an unquoted delimiter allows `$(...)`/backtick expansion, when
/// the line opens several heredocs, or when the heredoc is unterminated.
pub(in crate::turn) fn strip_inert_heredocs(command: &str) -> String {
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
                let cmp = if open.strip_tabs {
                    candidate.trim_start_matches('\t')
                } else {
                    candidate
                };
                cmp == open.delimiter
            })
        {
            let end = i + 1 + rel_end;
            let rest = format!("{} {}", &line[..open.start], &line[open.end..]);
            if heredoc_body_is_inert(&rest, &open, &lines[i + 1..end]) {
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

struct HeredocOpen {
    delimiter: String,
    quoted: bool,
    strip_tabs: bool,
    start: usize,
    end: usize,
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

fn detect_heredoc(line: &str) -> Option<HeredocOpen> {
    let start = find_heredoc_marker(line, 0)?;
    let mut pos = start + 2;
    let strip_tabs = line[pos..].starts_with('-');
    if strip_tabs {
        pos += 1;
    }
    pos += line[pos..].len() - line[pos..].trim_start_matches([' ', '\t']).len();
    let word = &line[pos..];
    let mut delimiter = String::new();
    let mut quoted = false;
    let mut consumed = 0usize;
    let mut chars = word.char_indices();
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
    // Several heredocs on one line are not handled: keep the command verbatim.
    if find_heredoc_marker(line, end).is_some() {
        return None;
    }
    Some(HeredocOpen {
        delimiter,
        quoted,
        strip_tabs,
        start,
        end,
    })
}

fn heredoc_body_is_inert(rest_of_line: &str, open: &HeredocOpen, body: &[&str]) -> bool {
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
    let feeds_interpreter = tokenize_shell(rest_of_line).iter().any(|tok| {
        let lower = tok.to_ascii_lowercase();
        let base = lower
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&lower)
            .trim_end_matches(".exe");
        INTERPRETERS.contains(&base)
    });
    if feeds_interpreter {
        return false;
    }
    if !open.quoted && body.iter().any(|l| l.contains("$(") || l.contains('`')) {
        return false;
    }
    true
}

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

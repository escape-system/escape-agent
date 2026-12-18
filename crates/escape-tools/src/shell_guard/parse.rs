pub(super) fn strip_trailing_comment(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in cmd.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => {
                escaped = true;
                out.push(ch);
            }
            '\'' if !in_double => {
                in_single = !in_single;
                out.push(ch);
            }
            '"' if !in_single => {
                in_double = !in_double;
                out.push(ch);
            }
            '#' if !in_single && !in_double => break,
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn strip_data_heredocs(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut pending_delim: Option<String> = None;

    for line in cmd.lines() {
        if let Some(delim) = &pending_delim {
            if line.trim() == delim.as_str() {
                pending_delim = None;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if let Some(delim) = detect_heredoc_delimiter(line) {
            pending_delim = Some(delim);
        }
    }
    out
}

fn detect_heredoc_delimiter(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'<' {
            if i + 2 < bytes.len() && bytes[i + 2] == b'<' {
                i += 3;
                continue;
            }
            let prefix = line[..i].to_lowercase();
            // Do not strip heredocs fed directly into a shell or script interpreter.
            let feeds_shell =
                prefix
                    .split([';', '&', '|', '('])
                    .next_back()
                    .is_some_and(|clause| {
                        let clause_norm = normalize_clause(clause);
                        let tokens: Vec<&str> = clause_norm.split_whitespace().collect();
                        tokens.iter().any(|tok| {
                            let base = tok
                                .rsplit(['/', '\\'])
                                .next()
                                .unwrap_or(tok)
                                .trim_end_matches(".exe");
                            matches!(
                                base,
                                "sh" | "bash"
                                    | "zsh"
                                    | "dash"
                                    | "ksh"
                                    | "ash"
                                    | "mksh"
                                    | "python"
                                    | "python2"
                                    | "python3"
                                    | "perl"
                                    | "ruby"
                                    | "node"
                                    | "pwsh"
                                    | "powershell"
                            )
                        })
                    });
            if feeds_shell {
                return None;
            }
            let mut rest = &line[i + 2..];
            if let Some(stripped) = rest.strip_prefix('-') {
                rest = stripped;
            }
            rest = rest.trim_start_matches([' ', '\t']);
            let token_end = rest
                .find([' ', '\t', ';', '&', '|', ')'])
                .unwrap_or(rest.len());
            let raw_token = rest[..token_end]
                .trim_matches('\'')
                .trim_matches('"')
                .trim_start_matches('\\');
            if !raw_token.is_empty() {
                return Some(raw_token.to_string());
            }
        }
        i += 1;
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClauseSep {
    Seq,
    AndOr,
    Background,
    End,
}

pub(super) fn split_shell_clauses(cmd: &str) -> Vec<(&str, ClauseSep)> {
    let bytes = cmd.as_bytes();
    let len = bytes.len();
    let mut clauses = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while i < len {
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
            b'|' if i + 1 < len && bytes[i + 1] == b'|' => {
                clauses.push((&cmd[start..i], ClauseSep::AndOr));
                i += 2;
                start = i;
            }
            b';' | b'\n' | b'|' => {
                clauses.push((&cmd[start..i], ClauseSep::Seq));
                i += 1;
                start = i;
            }
            b'&' => {
                if i + 1 < len && bytes[i + 1] == b'&' {
                    clauses.push((&cmd[start..i], ClauseSep::AndOr));
                    i += 2;
                    start = i;
                } else if (i > 0 && (bytes[i - 1] == b'>' || bytes[i - 1] == b'<'))
                    || (i + 1 < len && bytes[i + 1] == b'>')
                {
                    i += 1;
                } else {
                    clauses.push((&cmd[start..i], ClauseSep::Background));
                    i += 1;
                    start = i;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    if start < len {
        clauses.push((&cmd[start..len], ClauseSep::End));
    }

    clauses
}

pub(super) fn normalize_clause(raw: &str) -> &str {
    let mut s = raw
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    loop {
        if let Some(rest) = s.strip_prefix("env ") {
            s = rest.trim_start();
            continue;
        }
        if let Some((first, rest)) = s.split_once(char::is_whitespace)
            && first.contains('=')
            && !first.starts_with('=')
        {
            s = rest.trim_start();
            continue;
        }
        break;
    }
    s
}

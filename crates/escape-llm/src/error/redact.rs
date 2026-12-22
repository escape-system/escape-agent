//! URL credential stripping for provider errors and log lines.
//!
//! Strips `user:pass@` userinfo, `?query` parameters (such as Gemini `?key=...`),
//! and `#fragment` suffixes from URLs without disturbing surrounding prose or
//! email addresses.

const URL_SCHEMES: &[&str] = &["https", "http", "wss", "ws", "socks5h", "socks5", "ftp"];

/// Strip `user:pass@`, `?query`, and `#fragment` from a single URL string.
#[must_use]
pub fn redact_url(url: &str) -> String {
    let Some(pos) = url.find("://") else {
        return url.split(['?', '#']).next().unwrap_or(url).to_owned();
    };
    let scheme = &url[..pos];
    if !is_recognized_scheme(scheme) {
        return url.split(['?', '#']).next().unwrap_or(url).to_owned();
    }
    let after_scheme = &url[pos + 3..];
    redact_after_scheme(scheme, after_scheme)
}

/// Redact every URL embedded inside an arbitrary error string or log line.
#[must_use]
pub fn redact_urls(text: &str) -> String {
    if !text.contains("://") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find("://") {
        let sep = cursor + rel;
        let scheme_start = find_scheme_start(text, cursor, sep);
        let scheme = &text[scheme_start..sep];
        if !is_recognized_scheme(scheme) {
            out.push_str(&text[cursor..sep + 3]);
            cursor = sep + 3;
            continue;
        }
        out.push_str(&text[cursor..scheme_start]);
        let rest_start = sep + 3;
        let url_end = find_url_end(text, rest_start);
        let raw_after = &text[rest_start..url_end];
        let (trimmed_after, trailing_punct) = split_trailing_prose_punct(raw_after);
        out.push_str(&redact_after_scheme(scheme, trimmed_after));
        out.push_str(trailing_punct);
        cursor = url_end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn is_recognized_scheme(scheme: &str) -> bool {
    URL_SCHEMES
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
}

fn find_scheme_start(text: &str, floor: usize, sep: usize) -> usize {
    let mut start = sep;
    for (offset, ch) in text[floor..sep].char_indices().rev() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.') {
            start = floor + offset;
        } else {
            break;
        }
    }
    start
}

fn find_url_end(text: &str, start: usize) -> usize {
    text[start..]
        .find(|ch: char| {
            ch.is_whitespace() || matches!(ch, ')' | ']' | '}' | '"' | '\'' | '<' | '>' | '`')
        })
        .map_or(text.len(), |offset| start + offset)
}

fn split_trailing_prose_punct(raw_after: &str) -> (&str, &str) {
    let trimmed = raw_after.trim_end_matches([',', ';', '.']);
    (trimmed, &raw_after[trimmed.len()..])
}

fn redact_after_scheme(scheme: &str, after_scheme: &str) -> String {
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, rest)| rest);
    let tail = &after_scheme[authority_end..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path = &tail[..path_end];
    format!("{scheme}://{host_port}{path}")
}

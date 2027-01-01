//! Strict parsers and validators for external-agent CLI output, package specs,
//! repository slugs, and version banners.

use escape_types::ExternalAgentDescriptor;

use crate::acp::discovery::RuntimeVersion;

const MAX_OUTPUT_LINE_LEN: usize = 220;
const FALSE_POSITIVE_CODE_PREFIXES: &[&str] = &["HTTP", "PORT", "CODE", "ERR", "WARN", "INFO"];

/// Normalizes a `--version` banner (e.g. `"claude-agent-acp 1.4.2"`) to `"1.4.2"`
/// when a semantic triple is present, preserving raw output otherwise.
pub(crate) fn normalize_version_banner(raw: &str) -> String {
    let trimmed = raw.trim();
    RuntimeVersion::parse(trimmed).map_or_else(|| trimmed.to_owned(), |v| v.to_string())
}

/// Validates an npm package specifier (optionally `@scope/name`), rejecting flags,
/// whitespace, or shell metacharacters.
pub(super) fn is_valid_npm_package_name(raw: &str) -> bool {
    let spec = raw.trim();
    if spec.is_empty() || spec.len() > 214 || spec.starts_with('-') || spec.contains("..") {
        return false;
    }
    let valid_segment = |seg: &str| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if let Some(rest) = spec.strip_prefix('@') {
        rest.split_once('/')
            .is_some_and(|(scope, name)| valid_segment(scope) && valid_segment(name))
    } else {
        !spec.contains('/') && valid_segment(spec)
    }
}

/// Validates a GitHub `owner/repo` slug strictly.
pub(super) fn is_valid_github_repo(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.contains("..") || trimmed.len() > 140 {
        return false;
    }
    let valid_part = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    trimmed
        .split_once('/')
        .is_some_and(|(owner, repo)| !repo.contains('/') && valid_part(owner) && valid_part(repo))
}

/// Extracts a validated HTTPS authorization URL from a CLI output line.
pub(super) fn extract_https_url(line: &str) -> Option<String> {
    let cleaned = strip_ansi(line);
    for token in cleaned.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '(' | ')' | '<' | '>' | '[' | ']' | ',' | ';'
            )
        });
        let trimmed = trimmed.trim_end_matches('.');
        if !trimmed.starts_with("https://") {
            continue;
        }
        let Ok(parsed) = url::Url::parse(trimmed) else {
            continue;
        };
        if parsed.scheme() == "https" && parsed.host_str().is_some() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Extracts an OAuth device user code (e.g. `ABCD-1234`) while filtering common
/// false positives like dates (`2027-0101`), ports (`PORT-8080`), or log prefixes.
pub(super) fn extract_device_code(line: &str) -> Option<String> {
    let cleaned = strip_ansi(line);
    let lower = cleaned.to_ascii_lowercase();
    let has_context = lower.contains("code") || lower.contains("kod");
    for token in cleaned.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '(' | ')' | '<' | '>' | '[' | ']' | ',' | ';' | ':' | '.'
            )
        });
        let Some((left, right)) = trimmed.split_once('-') else {
            continue;
        };
        if !(4..=5).contains(&left.len()) || !(4..=5).contains(&right.len()) {
            continue;
        }
        if FALSE_POSITIVE_CODE_PREFIXES.contains(&left) {
            continue;
        }
        let valid_chars = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        };
        if !valid_chars(left) || !valid_chars(right) {
            continue;
        }
        let has_letter = trimmed.bytes().any(|b| b.is_ascii_uppercase());
        let has_digit = trimmed.bytes().any(|b| b.is_ascii_digit());
        // Require at least one letter unless explicit code context is present so
        // year/date pairs like `2027-0101` are never mistaken for device codes.
        if (has_letter && has_digit) || (has_context && (has_letter || has_digit)) {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Strips ANSI escape sequences and trims whitespace for safe UI display.
pub(super) fn sanitize_cli_line(line: &str) -> String {
    let stripped = strip_ansi(line);
    let trimmed = stripped.trim();
    if trimmed.chars().count() > MAX_OUTPUT_LINE_LEN {
        let mut out: String = trimmed.chars().take(MAX_OUTPUT_LINE_LEN).collect();
        out.push('…');
        out
    } else {
        trimmed.to_owned()
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                let _ = chars.next();
                for esc in chars.by_ref() {
                    if ('@'..='~').contains(&esc) {
                        break;
                    }
                }
            }
            continue;
        }
        if !ch.is_control() || ch == '\t' {
            out.push(ch);
        }
    }
    out
}

/// Builds the login binary & args purely from declarative descriptor metadata
/// (no hardcoded `match descriptor.kind`).
pub(super) fn declarative_login_invocation(
    descriptor: &ExternalAgentDescriptor,
    device_code: bool,
) -> Option<(Vec<String>, Vec<String>)> {
    let binary = descriptor
        .login_binary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| descriptor.binary_names.first().map(String::as_str))?;
    let args = if device_code && descriptor.supports_device_code {
        descriptor.device_code_args.clone()
    } else {
        descriptor.login_args.clone()
    };
    if descriptor.login_binary.is_none() && args.is_empty() && descriptor.login_command.is_none() {
        return None;
    }
    Some((vec![binary.to_owned()], args))
}

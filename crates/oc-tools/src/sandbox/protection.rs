//! Protected credential artifact markers and matching helpers.

use std::path::Path;

/// Protected filename/path markers blocked from direct tool reads/searches.
pub const PROTECTED_ARTIFACT_MARKERS: &[&str] = &[
    "antigravity-accounts.json",
    "acp-profiles.json",
    "antigravity-oauth-token",
    "application_default_credentials.json",
    "escape.db",
    "opencode-rust.db",
    ".ssh/id_",
    ".ssh/id_rsa",
    ".ssh/id_ed25519",
    ".aws/credentials",
    ".aws/config",
    ".netrc",
];

pub(crate) fn strip_quotes_and_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' | '\'' | '\\' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn wildcard_matches(pattern: &str, target: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), target.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn wildcard_token_marker(normalized: &str) -> Option<&'static str> {
    const WILDCARD_TARGETS: &[(&str, &str)] = &[
        ("id_rsa", "id_rsa"),
        ("id_ed25519", "id_ed25519"),
        ("id_ecdsa", "id_ecdsa"),
        ("antigravity-accounts.json", "antigravity-accounts"),
        ("acp-profiles.json", "acp-profiles"),
        ("antigravity-oauth-token", "antigravity-oauth"),
        (
            "application_default_credentials.json",
            "application_default",
        ),
        ("escape.db", "escape.db"),
        ("opencode-rust.db", "opencode-rust.db"),
        (".netrc", ".netrc"),
    ];
    if normalized.contains(".aws/") && (normalized.contains('*') || normalized.contains('?')) {
        return Some(".aws/");
    }
    if normalized.contains(".ssh/") && (normalized.contains('*') || normalized.contains('?')) {
        return Some(".ssh/");
    }
    for raw_token in
        normalized.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '=' | ','))
    {
        if !raw_token.contains('*') && !raw_token.contains('?') {
            continue;
        }
        let base = raw_token.rsplit('/').next().unwrap_or(raw_token);
        let literal: String = base.chars().filter(|c| !matches!(c, '*' | '?')).collect();
        if literal.len() < 4 {
            continue;
        }
        for &(artifact, marker) in WILDCARD_TARGETS {
            let prefix_len = 5.min(artifact.len());
            if wildcard_matches(base, artifact)
                && (base.contains('?')
                    || base.starts_with(&artifact[..prefix_len])
                    || artifact.starts_with(&literal))
            {
                return Some(marker);
            }
        }
    }
    None
}

/// Return matching protected marker if `text` references a protected secret path or artifact.
#[must_use]
pub fn matched_protected_marker(text: &str) -> Option<&'static str> {
    let normalized = text.replace('\\', "/").to_ascii_lowercase();
    if let Some(marker) = PROTECTED_ARTIFACT_MARKERS
        .iter()
        .copied()
        .find(|marker| normalized.contains(marker))
    {
        return Some(marker);
    }
    let unquoted = strip_quotes_and_escapes(text)
        .replace('\\', "/")
        .to_ascii_lowercase();
    if let Some(marker) = PROTECTED_ARTIFACT_MARKERS
        .iter()
        .copied()
        .find(|marker| unquoted.contains(marker))
    {
        return Some(marker);
    }
    wildcard_token_marker(&normalized).or_else(|| wildcard_token_marker(&unquoted))
}

/// Returns `true` when `path` (or its resolved symlink target) points to a protected secret artifact.
#[must_use]
pub fn is_protected_secret_path(path: &Path) -> bool {
    if matched_protected_marker(&path.to_string_lossy()).is_some() {
        return true;
    }
    let resolved = crate::util::canonicalize_with_ancestor(path);
    resolved != path && matched_protected_marker(&resolved.to_string_lossy()).is_some()
}

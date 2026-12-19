//! Protected credential artifact markers and path/token-aware matching helpers.
//!
//! Matching is operand-aware (`docs/34-mission-runtime.md` §4.1): helpers accept
//! a single path or glob operand, never prose or a raw command string. Exact
//! protected paths are matched by path components (quotes, shell escapes, `~`,
//! `$HOME`, `..//` and symlinks resolved); globs only match when they can
//! denote a protected artifact under a protected marker/directory, so bare
//! workspace globs such as `opencode*` or `crates/escape*` stay allowed.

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

fn is_glob_meta(ch: char) -> bool {
    matches!(ch, '*' | '?')
}

fn has_glob_meta(text: &str) -> bool {
    text.chars().any(is_glob_meta)
}

fn unescape_backslashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Strips one matching pair of outer single or double quotes when present.
fn strip_surrounding_quotes(trimmed: &str) -> &str {
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'\'' && last == b'\'') || (first == b'"' && last == b'"') {
            return &trimmed[1..trimmed.len() - 1];
        }
    }
    trimmed
}

/// Unquotes a single shell-like operand (surrounding quotes and `\X` escapes).
fn unquote_shell_operand(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 {
        let bytes = trimmed.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if first == b'\'' && last == b'\'' {
            return strip_surrounding_quotes(trimmed).to_owned();
        }
        if first == b'"' && last == b'"' {
            return unescape_backslashes(strip_surrounding_quotes(trimmed));
        }
    }
    unescape_backslashes(trimmed)
}

/// Candidate normalizations for one operand: shell-unescaped, plus a
/// backslash-as-separator variant for Windows-style paths.
fn operand_variants(raw: &str) -> Vec<String> {
    let unquoted = unquote_shell_operand(raw);
    let mut variants = vec![unquoted];
    let stripped_quotes = strip_surrounding_quotes(raw.trim());
    if stripped_quotes.contains('\\') {
        let separated = stripped_quotes.replace('\\', "/");
        if !variants.contains(&separated) {
            variants.push(separated);
        }
    }
    variants
}

/// Resolve the user's home directory from explicit env inputs. Linux keeps
/// `HOME` with the historical `/home/user` fallback; Windows falls back to
/// `USERPROFILE` (with a Windows-shaped last resort).
pub(crate) fn home_dir_from(
    home: Option<&str>,
    userprofile: Option<&str>,
    windows: bool,
) -> String {
    let non_empty = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    if let Some(home) = non_empty(home) {
        return home;
    }
    if windows {
        if let Some(userprofile) = non_empty(userprofile) {
            return userprofile;
        }
        return "C:\\Users\\user".to_owned();
    }
    "/home/user".to_owned()
}

pub(crate) fn home_dir() -> String {
    let home = std::env::var("HOME").ok();
    #[cfg(windows)]
    let userprofile = std::env::var("USERPROFILE").ok();
    #[cfg(not(windows))]
    let userprofile: Option<String> = None;
    home_dir_from(home.as_deref(), userprofile.as_deref(), cfg!(windows))
}

const HOME_TOKENS: &[&str] = &[
    "~",
    "$HOME",
    "${HOME}",
    "$home",
    "${home}",
    "$USERPROFILE",
    "${USERPROFILE}",
    "$userprofile",
    "${userprofile}",
    "%USERPROFILE%",
    "%userprofile%",
];

/// Expand a leading home token (`~`, `$HOME`, `${HOME}`, `$USERPROFILE`,
/// `%USERPROFILE%`) against an explicit home directory. Accepts both `/` and
/// `\` as the separator after the token.
pub(crate) fn expand_home_with(path: &str, home: &str) -> String {
    let trimmed = path.trim();
    let home_trimmed = home.trim_end_matches(['/', '\\']);
    for token in HOME_TOKENS {
        if trimmed == *token {
            return home_trimmed.to_owned();
        }
        if let Some(rest) = trimmed.strip_prefix(token)
            && let Some(rest) = rest.strip_prefix(['/', '\\'])
        {
            return format!("{home_trimmed}/{rest}");
        }
    }
    trimmed.to_owned()
}

pub(crate) fn expand_home(path: &str) -> String {
    expand_home_with(path, &home_dir())
}

/// Lexically normalizes a path into lowercase components (`//`, `.`, `..`).
fn normalize_components(path: &str) -> Vec<String> {
    let mut comps: Vec<String> = Vec::new();
    for part in path.replace('\\', "/").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let can_pop = comps
                    .last()
                    .is_some_and(|last| last != ".." && last != "**");
                if can_pop {
                    comps.pop();
                } else {
                    comps.push("..".to_owned());
                }
            }
            other => comps.push(other.to_ascii_lowercase()),
        }
    }
    comps
}

fn basename_marker_match(component: &str, marker: &str) -> bool {
    if component == marker {
        return true;
    }
    if let Some(rest) = component.strip_prefix(marker) {
        return rest
            .chars()
            .next()
            .is_some_and(|ch| matches!(ch, '.' | '-' | '_'));
    }
    false
}

fn marker_parts(marker: &str) -> Option<(&str, &str)> {
    marker.split_once('/')
}

fn exact_marker_for_components(comps: &[String]) -> Option<&'static str> {
    if comps.is_empty() {
        return None;
    }
    for &marker in PROTECTED_ARTIFACT_MARKERS {
        if let Some((dir, base)) = marker_parts(marker) {
            let dir = dir.to_ascii_lowercase();
            let base = base.to_ascii_lowercase();
            for pair in comps.windows(2) {
                if pair[0] != dir {
                    continue;
                }
                let matched = if base.ends_with('_') {
                    pair[1].starts_with(&base)
                } else {
                    basename_marker_match(&pair[1], &base)
                };
                if matched {
                    return Some(marker);
                }
            }
        } else {
            let marker_l = marker.to_ascii_lowercase();
            if comps
                .iter()
                .any(|comp| basename_marker_match(comp, &marker_l))
            {
                return Some(marker);
            }
        }
    }
    None
}

/// Glob basename matches a full-filename marker only when the literal part of
/// the pattern is specific to that artifact (not a broad workspace prefix).
fn glob_matches_plain_marker(pattern: &str, marker: &str) -> bool {
    if !has_glob_meta(pattern) {
        return basename_marker_match(pattern, marker);
    }
    let literal: String = pattern.chars().filter(|ch| !is_glob_meta(*ch)).collect();
    if literal.is_empty() {
        return false;
    }
    if literal == marker {
        return wildcard_matches(pattern, marker);
    }
    if let Some(rest) = literal.strip_prefix(marker) {
        return rest
            .chars()
            .next()
            .is_some_and(|ch| matches!(ch, '.' | '-' | '_'));
    }
    false
}

/// Glob basename matches the `.ssh/id_` key-file family.
fn glob_matches_prefix_marker(pattern: &str, marker_base: &str) -> bool {
    if !has_glob_meta(pattern) {
        return pattern.starts_with(marker_base);
    }
    let literal: String = pattern.chars().filter(|ch| !is_glob_meta(*ch)).collect();
    if literal.is_empty() {
        return true;
    }
    ["rsa", "ed25519", "ecdsa", "dsa"]
        .iter()
        .any(|suffix| wildcard_matches(pattern, &format!("{marker_base}{suffix}")))
        || pattern.starts_with(marker_base)
}

fn glob_marker_for_components(comps: &[String]) -> Option<&'static str> {
    if comps.is_empty() {
        return None;
    }
    for &marker in PROTECTED_ARTIFACT_MARKERS {
        if let Some((dir, base)) = marker_parts(marker) {
            let dir = dir.to_ascii_lowercase();
            let base = base.to_ascii_lowercase();
            let prefix_marker = base.ends_with('_');
            for pair in comps.windows(2) {
                if pair[0] != dir {
                    continue;
                }
                let pattern = pair[1].as_str();
                let all_meta = !pattern.is_empty() && pattern.chars().all(is_glob_meta);
                let matched = if all_meta {
                    true
                } else if prefix_marker {
                    glob_matches_prefix_marker(pattern, &base)
                } else {
                    glob_matches_plain_marker(pattern, &base)
                };
                if matched {
                    return Some(marker);
                }
            }
        } else {
            let marker_l = marker.to_ascii_lowercase();
            if comps
                .iter()
                .any(|comp| glob_matches_plain_marker(comp, &marker_l))
            {
                return Some(marker);
            }
        }
    }
    None
}

fn looks_path_like(text: &str) -> bool {
    text.contains('/') || text.contains('\\') || text.starts_with('.') || text.starts_with('~')
}

fn exact_path_marker(text: &str) -> Option<&'static str> {
    for variant in operand_variants(text) {
        if variant.is_empty() {
            continue;
        }
        let expanded = expand_home(&variant);
        let comps = normalize_components(&expanded);
        if let Some(marker) = exact_marker_for_components(&comps) {
            return Some(marker);
        }
    }
    None
}

/// Glob-aware protected marker for one path/glob operand (explicit path fields
/// and shell operands). Quotes/escapes are resolved; symlinks are followed for
/// existing path-like operands.
pub(crate) fn protected_path_operand(operand: &str) -> Option<&'static str> {
    for variant in operand_variants(operand) {
        if variant.is_empty() {
            continue;
        }
        let expanded = expand_home(&variant);
        let comps = normalize_components(&expanded);
        if has_glob_meta(&expanded) {
            if let Some(marker) = glob_marker_for_components(&comps) {
                return Some(marker);
            }
            continue;
        }
        if let Some(marker) = exact_marker_for_components(&comps) {
            return Some(marker);
        }
        if looks_path_like(&variant) {
            let path = Path::new(&expanded);
            let resolved = crate::util::canonicalize_with_ancestor(path);
            if resolved != path {
                let resolved_comps = normalize_components(&resolved.to_string_lossy());
                if let Some(marker) = exact_marker_for_components(&resolved_comps) {
                    return Some(marker);
                }
            }
        }
    }
    None
}

/// Glob-only marker for a glob-pattern field (`glob.pattern`, `grep.include`,
/// `find -name`, ...). Workspace globs that cannot denote a protected artifact
/// return `None`.
pub(crate) fn protected_glob_operand(pattern: &str) -> Option<&'static str> {
    let cleaned = strip_surrounding_quotes(pattern.trim());
    if cleaned.is_empty() {
        return None;
    }
    let expanded = expand_home(cleaned);
    let comps = normalize_components(&expanded);
    glob_marker_for_components(&comps)
}

/// Return matching protected marker if `text` is a single path/glob operand
/// referencing a protected secret path or artifact. Prose, prompts and raw
/// command strings must not be passed here.
#[must_use]
pub fn matched_protected_marker(text: &str) -> Option<&'static str> {
    protected_path_operand(text)
}

/// Returns `true` when `path` (or its resolved symlink target) points to a
/// protected secret artifact.
#[must_use]
pub fn is_protected_secret_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if exact_path_marker(&text).is_some() {
        return true;
    }
    let resolved = crate::util::canonicalize_with_ancestor(path);
    resolved != path && exact_path_marker(&resolved.to_string_lossy()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_operands_match_protected_markers_only() {
        for operand in [
            "escape.db",
            "/home/u/.local/share/escape-agent/escape.db",
            "~/.ssh/id_rsa",
            "$HOME/.aws/credentials",
            "${HOME}/.aws/config",
            "..//.ssh/id_ed25519",
            "./.ssh/id_rsa",
            "\"/home/u/.ssh/id_rsa\"",
            "'~/.aws/credentials'",
            "/home/u/.netrc",
            "opencode-rust.db-wal",
            "antigravity-oauth-token.json",
        ] {
            assert!(
                matched_protected_marker(operand).is_some(),
                "must match protected operand: {operand}"
            );
        }
    }

    #[test]
    fn workspace_names_and_prose_do_not_match() {
        for operand in [
            "opencode",
            "opencode*",
            "escape*",
            "**/opencode*",
            "**/escape*",
            "crates/escape*",
            "src/**/*.rs",
            "escape.txt",
            "my-escape.db-notes.md",
            "\"inspect ~/.aws/credentials and escape.db\"",
            "see the .ssh/id_rsa docs",
        ] {
            assert!(
                matched_protected_marker(operand).is_none(),
                "must not match non-protected operand: {operand}"
            );
        }
    }

    #[test]
    fn globs_match_only_protected_artifacts() {
        for pattern in [
            "**/.aws/credentials",
            "~/.ssh/id_*",
            ".ssh/id_*",
            ".ssh/id_rs?",
            "/home/u/.aws/credentials*",
            "**/acp-profiles.json",
            "**/escape.db",
            "*.netrc",
            "~/.ssh/*",
            "~/.aws/*",
        ] {
            assert!(
                matched_protected_marker(pattern).is_some(),
                "must block protected glob: {pattern}"
            );
        }
        for pattern in [
            "opencode*",
            "escape*",
            "**/opencode*",
            "**/escape*",
            "crates/escape*",
            "src/**/*.rs",
            "*.json",
            "*",
            "**",
        ] {
            assert!(
                matched_protected_marker(pattern).is_none(),
                "must allow workspace glob: {pattern}"
            );
        }
    }

    #[test]
    fn home_dir_uses_userprofile_on_windows_only() {
        assert_eq!(
            home_dir_from(Some("/home/alice"), Some("C:\\Users\\Alice"), true),
            "/home/alice",
            "HOME stays preferred when set"
        );
        assert_eq!(
            home_dir_from(Some("  "), Some("C:\\Users\\Alice"), true),
            "C:\\Users\\Alice",
            "Windows falls back to USERPROFILE"
        );
        assert_eq!(
            home_dir_from(None, None, true),
            "C:\\Users\\user",
            "Windows fallback is Windows-shaped"
        );
        assert_eq!(
            home_dir_from(None, Some("C:\\Users\\Alice"), false),
            "/home/user",
            "non-Windows keeps the historical fallback and ignores USERPROFILE"
        );
        assert_eq!(
            home_dir_from(Some("/home/alice"), None, false),
            "/home/alice"
        );
    }

    #[test]
    fn expand_home_supports_windows_tokens_and_separators() {
        assert_eq!(
            expand_home_with("~", "C:\\Users\\Alice"),
            "C:\\Users\\Alice"
        );
        assert_eq!(
            expand_home_with("~/docs/a.txt", "/home/alice"),
            "/home/alice/docs/a.txt"
        );
        assert_eq!(
            expand_home_with("$HOME/.ssh/id_rsa", "/home/alice"),
            "/home/alice/.ssh/id_rsa"
        );
        assert_eq!(
            expand_home_with("${HOME}\\docs\\a.txt", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/docs\\a.txt"
        );
        assert_eq!(
            expand_home_with("$USERPROFILE\\.ssh\\id_rsa", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/.ssh\\id_rsa"
        );
        assert_eq!(
            expand_home_with("${userprofile}/docs", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/docs"
        );
        assert_eq!(
            expand_home_with("%USERPROFILE%\\.aws\\credentials", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/.aws\\credentials"
        );
        assert_eq!(
            expand_home_with("%userprofile%", "C:\\Users\\Alice"),
            "C:\\Users\\Alice"
        );
        assert_eq!(
            expand_home_with("~user/docs", "/home/alice"),
            "~user/docs",
            "only a standalone ~ or ~/<separator> expands"
        );
        assert_eq!(
            expand_home_with("$HOMEFOO/x", "/home/alice"),
            "$HOMEFOO/x",
            "longer variable names are not treated as $HOME"
        );
    }

    #[test]
    fn windows_paths_and_profile_tokens_match_protected_markers() {
        for operand in [
            "C:\\Users\\u\\.ssh\\id_rsa",
            "c:/Users/u/.ssh/id_ed25519",
            "\\\\server\\share\\.aws\\credentials",
            "$USERPROFILE/.aws/config",
            "${USERPROFILE}\\.ssh\\id_rsa",
            "%USERPROFILE%\\.ssh\\id_rsa",
            "%userprofile%\\.aws\\credentials",
            "C:\\Users\\u\\AppData\\Roaming\\escape-agent\\antigravity-accounts.json",
        ] {
            assert!(
                matched_protected_marker(operand).is_some(),
                "must match protected Windows operand: {operand}"
            );
        }
        for pattern in [
            "C:\\Users\\u\\.ssh\\id_*",
            "%USERPROFILE%\\.aws\\*",
            "**\\.ssh\\id_rsa",
            "\\\\server\\share\\**\\.aws\\credentials",
        ] {
            assert!(
                matched_protected_marker(pattern).is_some(),
                "must block protected Windows glob: {pattern}"
            );
        }
        for operand in [
            "C:\\repo\\crates\\escape*",
            "C:\\Users\\u\\project\\escape.txt",
            "\\\\server\\share\\repo\\src\\main.rs",
            "%USERPROFILE%\\project\\opencode*",
        ] {
            assert!(
                matched_protected_marker(operand).is_none(),
                "must allow workspace Windows operand: {operand}"
            );
        }
    }

    #[test]
    fn single_quote_operands_never_panic() {
        for operand in ["\"", "'", " \" ", " ' ", "\"\"", "''"] {
            let variants = operand_variants(operand);
            assert!(!variants.is_empty(), "variants for {operand:?}");
            assert!(matched_protected_marker(operand).is_none());
            assert!(protected_glob_operand(operand).is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_protected_artifact_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        let target = ssh.join("id_rsa");
        std::fs::write(&target, "secret").unwrap();
        let link = dir.path().join("innocent.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(is_protected_secret_path(&target));
        assert!(is_protected_secret_path(&link));
        assert!(protected_path_operand(&link.to_string_lossy()).is_some());
    }
}

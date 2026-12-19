use std::path::{Component, Path, PathBuf};

use crate::util::is_absolute_for;

fn lexical_normalize(path: &Path) -> String {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// Lexically normalizes `raw` against `directory` (`~`/`$HOME`/
/// `$USERPROFILE`/`%USERPROFILE%` expanded).
#[must_use]
pub fn normalize_path(directory: &str, raw: &str) -> String {
    normalize_path_for(directory, raw, cfg!(windows))
}

/// Path-flavor-parameterized normalization used by tests to exercise Windows
/// drive-letter and UNC handling on any host.
pub(crate) fn normalize_path_for(directory: &str, raw: &str, windows: bool) -> String {
    let expanded = crate::sandbox::expand_home(raw.trim());
    let path = Path::new(&expanded);
    let joined = if is_absolute_for(&expanded, windows) {
        path.to_path_buf()
    } else {
        Path::new(directory).join(path)
    };
    lexical_normalize(&joined)
}

/// Normalizes and resolves symlinks through the nearest existing ancestor.
#[must_use]
pub fn canonical_path(directory: &str, raw: &str) -> String {
    let normalized = normalize_path(directory, raw);
    crate::util::canonicalize_with_ancestor(Path::new(&normalized))
        .to_string_lossy()
        .into_owned()
}

fn glob_segment(pattern: &[char], text: &[char]) -> bool {
    let mut p = 0usize;
    let mut t = 0usize;
    let mut star: Option<usize> = None;
    let mut resume = 0usize;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some(index) = star {
            p = index + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn glob_parts(pattern: &str, text: &str) -> bool {
    let pattern_clean = pattern.replace('\\', "/");
    let text_clean = text.replace('\\', "/");
    let pattern: Vec<&str> = pattern_clean.split('/').collect();
    let text: Vec<&str> = text_clean.split('/').collect();
    glob_parts_rec(&pattern, &text)
}

fn glob_parts_rec(pattern: &[&str], text: &[&str]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((&"**", rest)) => (0..=text.len()).any(|skip| glob_parts_rec(rest, &text[skip..])),
        Some((segment, rest)) => {
            let Some((first, tail)) = text.split_first() else {
                return false;
            };
            let p: Vec<char> = segment.chars().collect();
            let t: Vec<char> = first.chars().collect();
            glob_segment(&p, &t) && glob_parts_rec(rest, tail)
        }
    }
}

/// Matches a normalized absolute path against one path glob (workspace-relative
/// or absolute; leading `**/` matches zero or more directories).
#[must_use]
pub fn path_matches_glob(directory: &str, path: &str, pattern: &str) -> bool {
    path_matches_glob_for(directory, path, pattern, cfg!(windows))
}

/// Path-flavor-parameterized glob match for host-independent tests.
pub(crate) fn path_matches_glob_for(
    directory: &str,
    path: &str,
    pattern: &str,
    windows: bool,
) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    let expanded = crate::sandbox::expand_home(pattern);
    let base = normalize_path_for(directory, ".", windows).replace('\\', "/");
    let candidate = path.replace('\\', "/");
    if is_absolute_for(&expanded, windows) {
        let normalized = lexical_normalize(Path::new(&expanded)).replace('\\', "/");
        return glob_parts(&normalized, &candidate);
    }
    if glob_parts(&expanded, &candidate) {
        return true;
    }
    if let Some(relative) = candidate.strip_prefix(&format!("{base}/")) {
        if glob_parts(&expanded, relative) {
            return true;
        }
        if !expanded.contains(['/', '\\']) {
            let basename = Path::new(&candidate)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            return glob_parts(&expanded, basename);
        }
    }
    false
}

/// True when `raw` (lexical or symlink-resolved) matches any glob pattern.
#[must_use]
pub fn path_matches_any(directory: &str, raw: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let normalized = normalize_path(directory, raw);
    let canonical = canonical_path(directory, raw);
    patterns.iter().any(|pattern| {
        path_matches_glob(directory, &normalized, pattern)
            || path_matches_glob(directory, &canonical, pattern)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_drive_and_unc_paths_match_glob_patterns() {
        assert_eq!(
            normalize_path_for("/repo", "C:\\repo\\src\\lib.rs", true),
            "C:\\repo\\src\\lib.rs"
        );
        assert!(path_matches_glob_for(
            "C:\\repo",
            "C:\\repo\\src\\lib.rs",
            "C:\\repo\\**\\*.rs",
            true
        ));
        assert!(path_matches_glob_for(
            "C:\\repo",
            "C:/repo/src/lib.rs",
            "C:/repo/**/*.rs",
            true
        ));
        assert!(path_matches_glob_for(
            "C:\\repo",
            "C:\\repo\\src\\lib.rs",
            "src\\**\\*.rs",
            true
        ));
        assert!(path_matches_glob_for(
            "\\\\server\\share\\repo",
            "\\\\server\\share\\repo\\src\\lib.rs",
            "src\\**\\*.rs",
            true
        ));
        assert!(!path_matches_glob_for(
            "C:\\repo",
            "C:\\repo\\src\\lib.rs",
            "C:\\repo\\docs\\**",
            true
        ));
    }

    #[cfg(unix)]
    #[test]
    fn posix_relative_and_absolute_behavior_is_preserved() {
        assert_eq!(
            normalize_path_for("/repo", "src/lib.rs", false),
            "/repo/src/lib.rs"
        );
        assert_eq!(
            normalize_path_for("/repo", "/abs/lib.rs", false),
            "/abs/lib.rs"
        );
        assert_eq!(
            normalize_path_for("/repo", "../sibling/lib.rs", false),
            "/sibling/lib.rs"
        );
        assert!(path_matches_glob_for(
            "/repo",
            "/repo/a/b.rs",
            "**/b.rs",
            false
        ));
        assert!(path_matches_glob_for(
            "/repo",
            "src\\lib\\a.rs",
            "src\\**\\*.rs",
            false
        ));
        assert!(!path_matches_glob_for(
            "/repo",
            "/repo/docs/a.rs",
            "src\\**\\*.rs",
            false
        ));
    }

    #[test]
    fn home_expansion_supports_windows_profile_forms() {
        assert_eq!(
            crate::sandbox::expand_home_with("~/.ssh/id_rsa", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/.ssh/id_rsa"
        );
        assert_eq!(
            crate::sandbox::expand_home_with("%USERPROFILE%/.aws/config", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/.aws/config"
        );
        assert_eq!(
            crate::sandbox::expand_home_with(
                "${USERPROFILE}\\.ssh\\id_ed25519",
                "C:\\Users\\Alice"
            ),
            "C:\\Users\\Alice/.ssh\\id_ed25519"
        );
    }
}

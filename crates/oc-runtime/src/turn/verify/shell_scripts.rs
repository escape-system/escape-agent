use std::path::Path;

const SCRIPT_EXTENSIONS: &[&str] = &[
    "sh", "bash", "zsh", "py", "js", "mjs", "cjs", "ts", "rb", "pl",
];

const VERIFY_KEYWORDS: &[&str] = &[
    "verify",
    "verification",
    "test",
    "tests",
    "check",
    "checks",
    "lint",
    "build",
    "ci",
];

/// Conservative script classification used when no workspace manifest recipe
/// exists yet: only script paths whose stem contains a verification keyword
/// (for example `scripts/verify.sh`, `./run-tests.sh` or `scripts/check.py`)
/// count as verification. Arbitrary helper scripts stay unclassified unless
/// tool/job metadata explicitly marks them `verification: true`.
pub(super) fn is_known_verification_script(path: &str) -> bool {
    let trimmed = path.trim().trim_matches(|ch| ch == '"' || ch == '\'');
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return false;
    }
    let path = Path::new(trimmed);
    let Some(ext) = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return false;
    };
    if !SCRIPT_EXTENSIONS.contains(&ext.as_str()) {
        return false;
    }
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    stem.split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .any(|token| VERIFY_KEYWORDS.contains(&token))
}

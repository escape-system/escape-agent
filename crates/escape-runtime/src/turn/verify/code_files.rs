use std::path::Path;

const NON_CODE_EXTENSIONS: &[&str] = &[
    "md", "markdown", "rst", "txt", "text", "log", "csv", "tsv", "png", "jpg", "jpeg", "gif",
    "svg", "ico", "lock",
];

const NON_CODE_FILENAMES: &[&str] = &[
    "license",
    "readme",
    "notice",
    "authors",
    "contributors",
    "changelog",
    "codeowners",
];

/// Returns true when `path` points to a code or configuration file that affects runtime behavior.
#[must_use]
pub fn is_code_file(path: &str) -> bool {
    let p = Path::new(path);
    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
        let lower = name.to_lowercase();
        if NON_CODE_FILENAMES.contains(&lower.as_str()) {
            return false;
        }
    }
    if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_lowercase();
        if NON_CODE_EXTENSIONS.contains(&lower.as_str()) {
            return false;
        }
    }
    true
}

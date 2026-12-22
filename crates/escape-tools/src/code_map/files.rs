//! Workspace file discovery and bounded reads shared by the `code_map` operations.

use std::fs;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

use crate::{ToolContext, ToolError};

const MAX_FILE_SIZE_BYTES: u64 = 4 * 1024 * 1024; // 4 MB cap

/// Helper to read a file up to `MAX_FILE_SIZE_BYTES`.
pub(crate) fn read_bounded_file(path: &Path) -> Result<String, ToolError> {
    if crate::sandbox::is_protected_secret_path(path) {
        return Err(ToolError::new(format!(
            "Access denied: protected credential artifact {}",
            path.display()
        )));
    }
    let metadata = fs::metadata(path).map_err(|e| ToolError::new(e.to_string()))?;
    if metadata.len() > MAX_FILE_SIZE_BYTES {
        return Err(ToolError::new(format!(
            "File exceeds maximum analysis size (4 MB): {}",
            path.display()
        )));
    }
    fs::read_to_string(path).map_err(|e| ToolError::new(e.to_string()))
}

/// Apply standard read-only hardening flags to async `tokio::process::Command` `git`.
pub(in crate::code_map) fn harden_git_tokio_command(cmd: &mut tokio::process::Command) {
    cmd.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "diff.external=",
        "-c",
        "core.sshCommand=false",
    ]);
    #[cfg(windows)]
    crate::util::hide_console_tokio(cmd);
}

/// Collect source files using live `tools.search` defaults (gitignored excluded
/// by default for indexing performance; hidden follows `include_hidden`).
pub(crate) fn collect_code_files(
    ctx: &ToolContext,
    root: &Path,
) -> Result<Vec<PathBuf>, ToolError> {
    let mut files = Vec::new();
    let include_gitignored = crate::search_defaults::code_intel_include_gitignored();
    let include_hidden = crate::search_defaults::include_hidden();
    let walker = WalkBuilder::new(root)
        .standard_filters(!include_gitignored)
        .hidden(!include_hidden)
        .parents(true)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"))
        .build();

    for entry in walker {
        if let Some(ref cancel) = ctx.cancel
            && cancel.is_cancelled()
        {
            return Err(ToolError::new("Tool execution cancelled"));
        }
        let Ok(entry) = entry else { continue };
        let p = entry.path();
        if p.is_file() && is_code_extension(p) && !crate::sandbox::is_protected_secret_path(p) {
            files.push(p.to_path_buf());
        }
    }
    Ok(files)
}

pub(super) fn is_code_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "py"
            | "go"
            | "c"
            | "cpp"
            | "cc"
            | "h"
            | "hpp"
            | "md"
            | "toml"
            | "json"
    )
}

pub(crate) fn relative_to(root: &Path, target: &Path) -> String {
    let raw = if let Ok(rel) = target.strip_prefix(root) {
        rel.to_string_lossy().into_owned()
    } else {
        target.to_string_lossy().into_owned()
    };
    raw.replace('\\', "/")
}

/// Relative scope prefix when `target_path` is nested inside `root`.
pub(crate) fn relative_scope(root: &Path, target_path: &Path) -> Option<String> {
    if target_path == root {
        return None;
    }
    let rel = relative_to(root, target_path).replace('\\', "/");
    let trimmed = rel.trim_matches('/').to_string();
    if trimmed.is_empty() || trimmed == "." {
        None
    } else {
        Some(trimmed)
    }
}

/// Resolves the workspace root directory for `target_path`.
pub(crate) fn tree_root_for(ctx: &ToolContext, target_path: &Path) -> PathBuf {
    if target_path.starts_with(&ctx.directory) {
        ctx.directory.clone()
    } else if target_path.is_file() {
        target_path.parent().unwrap_or(target_path).to_path_buf()
    } else {
        target_path.to_path_buf()
    }
}

/// Escapes XML attribute metacharacters so user queries and file names stay
/// well-formed inside structured tool output tags.
pub(in crate::code_map) fn xml_attr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\r' | '\t' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

/// Process-unique scratch file that removes itself on drop.
pub(crate) struct TempScratchFile(PathBuf);

impl TempScratchFile {
    pub(crate) fn write_new(
        prefix: &str,
        suffix: &str,
        contents: &[u8],
    ) -> Result<Self, ToolError> {
        let name = format!(
            "{prefix}-{}-{}{suffix}",
            std::process::id(),
            crate::util::unique()
        );
        let path = std::env::temp_dir().join(name);
        crate::util::atomic_write(&path, contents)
            .map_err(|e| ToolError::new(format!("Failed to write temp file: {e}")))?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempScratchFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_to_normalizes_windows_separators_to_forward_slashes() {
        assert_eq!(
            relative_to(Path::new("/repo"), Path::new("/repo/src/lib.rs")),
            "src/lib.rs"
        );
        assert_eq!(
            relative_to(Path::new("/repo"), Path::new("/repo/src\\lib.rs")),
            "src/lib.rs"
        );
        assert!(
            !relative_to(Path::new("C:\\repo"), Path::new("C:\\repo\\src\\lib.rs")).contains('\\')
        );
    }
}

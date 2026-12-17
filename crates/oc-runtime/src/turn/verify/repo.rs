use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{is_code_file, split_shell_segments, strip_command_wrappers, tokenize_shell};

/// Code files that belong to one repository root, expressed repo-relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct RepoFileGroup {
    pub(in crate::turn) repo_root: PathBuf,
    pub(in crate::turn) files: Vec<String>,
}

/// Resolves the command working directory from `workdir`, leading `cd`
/// prefixes and `directory`. A trailing non-`cd` segment stops prefix folding.
pub(in crate::turn) fn command_workdir(
    directory: &Path,
    input_workdir: Option<&str>,
    command: &str,
) -> PathBuf {
    let base = absolute_normalized(directory);
    let mut cwd = match input_workdir.filter(|value| !value.trim().is_empty()) {
        Some(raw) => absolute_normalized(&base.join(raw)),
        None => base.clone(),
    };
    for segment in split_shell_segments(command) {
        let tokens = tokenize_shell(&segment);
        let idx = strip_command_wrappers(&tokens);
        let Some(first) = tokens.get(idx).map(String::as_str) else {
            continue;
        };
        if first != "cd" {
            break;
        }
        let Some(target) = tokens.get(idx + 1).filter(|arg| !arg.starts_with('-')) else {
            break;
        };
        cwd = absolute_normalized(&cwd.join(target));
    }
    cwd
}

/// Resolves the repository root for a run from explicit metadata, changed
/// files, command `cd` prefixes or the workdir's nearest repo marker.
pub(in crate::turn) fn resolve_repo_root(
    directory: &Path,
    workdir: &Path,
    changed_files: &[String],
    explicit_root: Option<&str>,
) -> Option<PathBuf> {
    if let Some(explicit) = explicit_root.filter(|value| !value.trim().is_empty()) {
        let base = absolute_normalized(workdir);
        return Some(absolute_normalized(&base.join(explicit)));
    }
    if let Some(root) = changed_files
        .iter()
        .find_map(|file| root_for_file(directory, file))
    {
        return Some(root);
    }
    implicit_root_for_dir(workdir)
}

/// Groups changed files by the repository root that owns each file.
pub(in crate::turn) fn group_changed_files(
    directory: &Path,
    files: &[String],
) -> Vec<RepoFileGroup> {
    let base = absolute_normalized(directory);
    let mut groups: Vec<RepoFileGroup> = Vec::new();
    for raw in files {
        let abs = absolute_normalized(&base.join(raw));
        let Some(root) = root_for_abs(&abs, &base) else {
            continue;
        };
        let rel = match abs.strip_prefix(&root) {
            Ok(rel) => rel_string(rel),
            Err(_) => rel_string(&abs),
        };
        if rel.is_empty() {
            continue;
        }
        if let Some(group) = groups.iter_mut().find(|group| group.repo_root == root) {
            if !group.files.iter().any(|existing| existing == &rel) {
                group.files.push(rel);
            }
        } else {
            groups.push(RepoFileGroup {
                repo_root: root,
                files: vec![rel],
            });
        }
    }
    for group in &mut groups {
        group.files.sort();
    }
    groups
}

/// Computes a deterministic SHA-256 over sorted `(repo-relative path, content
/// digest)` pairs for the current mutated/dirty code files of `repo_root`.
pub(in crate::turn) fn snapshot_hash(
    repo_root: &Path,
    ledger_files: &[String],
    extra_files: &[String],
) -> String {
    let mut files: Vec<String> = ledger_files
        .iter()
        .chain(extra_files.iter())
        .map(|file| normalize_relative(file))
        .filter(|file| !file.is_empty() && is_code_file(file))
        .collect();
    files.sort();
    files.dedup();

    let mut hasher = Sha256::new();
    for file in &files {
        let digest = content_digest(&repo_root.join(file));
        hasher.update(file.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update(b"\n");
    }
    hex(&hasher.finalize())
}

/// Normalizes an absolute or relative path against `base` without requiring
/// the path to exist, resolving `.` and `..` lexically.
pub(in crate::turn) fn absolute_normalized(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize_components(&absolute)
}

fn normalize_components(path: &Path) -> PathBuf {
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
    out
}

fn normalize_relative(raw: &str) -> String {
    let path = Path::new(raw.trim());
    if path.is_absolute() {
        return rel_string(path);
    }
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn rel_string(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn content_digest(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => hex(&Sha256::digest(&bytes)),
        Err(_) => "missing".to_owned(),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn root_for_file(directory: &Path, raw: &str) -> Option<PathBuf> {
    let base = absolute_normalized(directory);
    let abs = absolute_normalized(&base.join(raw));
    root_for_abs(&abs, &base)
}

fn root_for_abs(abs: &Path, base: &Path) -> Option<PathBuf> {
    let start = abs.parent().unwrap_or(abs);
    if let Some(root) = nearest_repo_root(start)
        && root != Path::new("/root")
    {
        return Some(root);
    }
    if base != Path::new("/root") && abs.starts_with(base) {
        return Some(base.to_path_buf());
    }
    None
}

fn implicit_root_for_dir(dir: &Path) -> Option<PathBuf> {
    let normalized = absolute_normalized(dir);
    if let Some(root) = nearest_repo_root(&normalized)
        && root != Path::new("/root")
    {
        return Some(root);
    }
    if normalized == Path::new("/root") {
        return None;
    }
    Some(normalized)
}

fn nearest_repo_root(start: &Path) -> Option<PathBuf> {
    let normalized = absolute_normalized(start);
    let mut marker_candidate = None;
    for ancestor in normalized.ancestors() {
        if ancestor.join(".git").exists() {
            return Some(ancestor.to_path_buf());
        }
        if marker_candidate.is_none() && has_repo_marker(ancestor) {
            marker_candidate = Some(ancestor.to_path_buf());
        }
    }
    marker_candidate
}

fn has_repo_marker(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file()
        || dir.join("pyproject.toml").is_file()
        || dir.join("package.json").is_file()
}

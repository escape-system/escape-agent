//! Pre-write snapshots for the revert engine.
//!
//! Before `write`, `edit` or `patch` runs, the runtime copies the current bytes
//! of every file the call is about to touch. The rows are keyed by session and
//! the assistant message `seq` that produced them, so `revert` can restore the
//! tree to the state as of any message and `clear` can drop everything after
//! it.
//!
//! Capture is strictly best effort: an unreadable file, an oversized file or a
//! storage failure is logged and never fails the tool call.

use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use escape_store::NewSnapshot;
use escape_types::{EventId, now_millis};
use serde_json::Value;

use crate::runtime::Runtime;

/// Largest file body persisted in a snapshot row.
const CONTENT_CAP: u64 = 5 * 1024 * 1024;

/// Capture the pre-image of every path `tool_name` is about to modify.
///
/// Only mutating file tools are captured. Targets are resolved against
/// `directory` and anything that escapes it (lexically or through a symlink)
/// is skipped: external edits are not the session's to revert.
pub(crate) fn is_symbol_edit_preview(input: &Value) -> bool {
    input.get("operation").and_then(Value::as_str) == Some("preview")
}

fn extract_symbol_file(sym: &str) -> Option<String> {
    let sym = sym.trim();
    if let Some(rest) = sym.strip_prefix('@') {
        let file = rest
            .rsplit_once(':')
            .filter(|(_, suffix)| !suffix.contains(['/', '\\']))
            .map_or(rest, |(f, _)| f)
            .trim();
        return (!file.is_empty()).then(|| file.to_owned());
    }
    if !sym.contains("::")
        && let Some((file, suffix)) = sym.rsplit_once(':')
        && !suffix.trim().is_empty()
        && !suffix.contains(['/', '\\'])
    {
        let trimmed = file.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    None
}

pub(crate) fn symbol_edit_target_paths(input: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !paths.contains(&candidate) {
            paths.push(candidate);
        }
    };
    if let Some(raw) = input
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_unique(raw.to_owned());
    }
    if let Some(sym) = input.get("symbol").and_then(Value::as_str)
        && let Some(file) = extract_symbol_file(sym)
    {
        push_unique(file);
    }
    if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        for edit in edits {
            if let Some(raw) = edit
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                push_unique(raw.to_owned());
            } else if let Some(sym) = edit.get("symbol").and_then(Value::as_str)
                && let Some(file) = extract_symbol_file(sym)
            {
                push_unique(file);
            }
        }
    }
    paths
}

pub(crate) fn symbol_edit_target_path(input: &Value) -> Option<String> {
    symbol_edit_target_paths(input).into_iter().next()
}

pub(crate) async fn capture_before_tool(
    runtime: &Runtime,
    session_id: &str,
    message_id: &str,
    tool_name: &str,
    tool_call_id: &str,
    input: &Value,
    directory: &str,
) {
    if runtime
        .inner
        .config
        .config
        .merged()
        .get("snapshots")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return;
    }

    let targets = match tool_name {
        "write" | "edit" => match input.get("path").and_then(Value::as_str) {
            Some(raw) => vec![raw.to_owned()],
            None => Vec::new(),
        },
        "patch" => match input.get("patchText").and_then(Value::as_str) {
            Some(text) => escape_tools::patch::patch_targets(text),
            None => Vec::new(),
        },
        "symbol_edit" => {
            if is_symbol_edit_preview(input) {
                return;
            }
            symbol_edit_target_paths(input)
        }
        _ => return,
    };

    let mut paths: Vec<PathBuf> = Vec::with_capacity(targets.len());
    for raw in targets {
        let Some(resolved) = resolve(directory, &raw) else {
            continue;
        };
        if !paths.iter().any(|known| same_path(known, &resolved)) {
            paths.push(resolved);
        }
    }
    if paths.is_empty() {
        return;
    }

    let store = &runtime.inner.config.store;
    let seq = match store.message_seq(session_id, message_id).await {
        Ok(Some(seq)) => seq,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(error = %error, "snapshot seq lookup failed");
            return;
        }
    };
    let Ok(seq) = i64::try_from(seq) else {
        tracing::warn!(seq, "snapshot seq does not fit i64");
        return;
    };

    let created = now_millis();
    for path in paths {
        let row = NewSnapshot {
            id: snapshot_id(),
            session_id: session_id.to_owned(),
            message_id: message_id.to_owned(),
            seq,
            tool_call_id: tool_call_id.to_owned(),
            path: path.to_string_lossy().into_owned(),
            existed: true,
            skipped: false,
            content: None,
            time_created: created,
        };
        let row = sample(&path, row);
        if let Err(error) = store.insert_snapshot(row).await {
            tracing::warn!(error = %error, path = %path.display(), "snapshot insert failed");
        }
    }
}

/// Fill the sampled fields of `row` from the file at `path`.
fn sample(path: &Path, mut row: NewSnapshot) -> NewSnapshot {
    match std::fs::metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            row.existed = false;
        }
        Err(_) => {
            row.skipped = true;
        }
        Ok(meta) if !meta.is_file() || meta.len() > CONTENT_CAP => {
            row.skipped = true;
        }
        Ok(meta) => match std::fs::File::open(path) {
            Ok(file) => {
                let cap = usize::try_from(CONTENT_CAP).unwrap_or(usize::MAX);
                let capacity = usize::try_from(meta.len()).unwrap_or(cap);
                let mut bytes = Vec::with_capacity(capacity.min(cap));
                let mut handle = file.take(CONTENT_CAP + 1);
                match handle.read_to_end(&mut bytes) {
                    Ok(_) if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > CONTENT_CAP => {
                        row.skipped = true;
                    }
                    Ok(_) => row.content = Some(bytes),
                    Err(_) => row.skipped = true,
                }
            }
            Err(_) => row.skipped = true,
        },
    }
    row
}

/// `snap_` id sharing the wire shape of event ids.
fn snapshot_id() -> String {
    let event = EventId::new();
    let raw = event
        .as_str()
        .strip_prefix("evt_")
        .unwrap_or(event.as_str());
    format!("snap_{raw}")
}

/// Canonicalizes `path` or walks up to its nearest existing canonicalizable ancestor.
pub(crate) fn canonical_with_ancestors(path: &Path) -> Option<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Some(real);
    }
    let mut tail = Vec::new();
    let mut cursor = path;
    loop {
        let name = cursor.file_name()?;
        tail.push(name.to_os_string());
        cursor = cursor.parent()?;
        if let Ok(mut real) = std::fs::canonicalize(cursor) {
            for segment in tail.into_iter().rev() {
                real.push(segment);
            }
            return Some(real);
        }
    }
}

/// Resolve a tool target against the session directory, refusing escapes.
fn resolve(directory: &str, raw: &str) -> Option<PathBuf> {
    let base = lexical(Path::new(directory));
    let raw_path = Path::new(raw);
    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        base.join(raw_path)
    };
    let resolved = lexical(&joined);
    if !confined(&base, &resolved) {
        return None;
    }

    // Symlinks can point outside the directory even when the joined path looks
    // confined; verify the canonical target (or nearest existing ancestor) fails closed.
    if let Ok(root) = std::fs::canonicalize(&base) {
        let real = canonical_with_ancestors(&resolved)?;
        if !confined(&root, &real) {
            return None;
        }
    }

    Some(resolved)
}

/// Remove `.` and fold `..` without touching the filesystem.
fn lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Windows-aware containment check on slash-normalized, lowercased text.
fn confined(directory: &Path, path: &Path) -> bool {
    let base = normalize_text(directory);
    let path = normalize_text(path);
    path == base || path.starts_with(&format!("{base}/"))
}

fn same_path(left: &Path, right: &Path) -> bool {
    normalize_text(left) == normalize_text(right)
}

fn normalize_text(path: &Path) -> String {
    #[cfg(windows)]
    let mut text = path.to_string_lossy().replace('\\', "/").to_lowercase();
    #[cfg(not(windows))]
    let mut text = path.to_string_lossy().replace('\\', "/");
    while text.len() > 1 && text.ends_with('/') && !text.ends_with(":/") {
        text.pop();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_folds_dot_and_parent_components() {
        let base = if cfg!(windows) { r"C:\work" } else { "/work" };
        let path = Path::new(base).join("a/./b/../c.txt");
        assert_eq!(lexical(&path), Path::new(base).join("a/c.txt"));
    }

    #[test]
    fn resolve_rejects_escapes() {
        let directory = if cfg!(windows) { r"C:\work" } else { "/work" };
        assert!(resolve(directory, "../outside.txt").is_none());
        assert!(resolve(directory, "inside.txt").is_some());
    }

    #[test]
    fn snapshot_ids_use_snap_prefix() {
        let id = snapshot_id();
        assert!(id.starts_with("snap_"), "got {id}");
        assert_eq!(id.len(), 31);
    }

    #[test]
    fn symbol_edit_target_path_handles_at_line_and_drive_letters() {
        use serde_json::json;

        assert_eq!(
            symbol_edit_target_path(&json!({ "path": "src/lib.rs", "symbol": "foo" })).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            symbol_edit_target_path(&json!({ "symbol": "@src/lib.rs:42" })).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            symbol_edit_target_path(&json!({ "symbol": "@C:\\repo\\src\\lib.rs:42" })).as_deref(),
            Some("C:\\repo\\src\\lib.rs")
        );
        assert_eq!(
            symbol_edit_target_path(&json!({ "symbol": "C:\\repo\\src\\lib.rs:foo" })).as_deref(),
            Some("C:\\repo\\src\\lib.rs")
        );
        assert_eq!(
            symbol_edit_target_path(&json!({ "symbol": "Type::method" })),
            None
        );
        assert_eq!(
            symbol_edit_target_path(&json!({ "symbol": "@C:\\repo\\src\\lib.rs" })).as_deref(),
            Some("C:\\repo\\src\\lib.rs")
        );
    }
}

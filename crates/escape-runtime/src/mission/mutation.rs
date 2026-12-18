//! Mission-aware mutation capture (`docs/34-mission-runtime.md` §5.1.2).
//!
//! Emits durable `mutation.recorded` events carrying the real `tool_call_id`
//! and actor session. The snapshot hash algorithm matches
//! `turn::verify::repo::snapshot_hash` so mutation and verification evidence
//! line up byte-for-byte.

use std::fmt::Write as _;
use std::path::{Component, Path};

use escape_types::payload::MutationRecorded;
use sha2::{Digest, Sha256};

use crate::runtime::Runtime;

/// Records one repository mutation group with its provider tool-call id.
pub(crate) async fn record_mutation_group(
    runtime: &Runtime,
    session_id: &str,
    directory: &str,
    tool: &str,
    tool_call_id: Option<&str>,
    repo_root: &Path,
    files: &[String],
) {
    if files.is_empty() {
        return;
    }
    let repo_root_text = repo_root.to_string_lossy().into_owned();
    let existing = runtime
        .inner
        .config
        .store
        .list_mutations(&repo_root_text, 500)
        .await
        .unwrap_or_default();
    let mut ledger_files: Vec<String> = existing.into_iter().flat_map(|row| row.files).collect();
    ledger_files.extend(files.iter().cloned());
    let hash = mission_snapshot_hash(repo_root, &ledger_files);
    let payload = MutationRecorded {
        session_id: session_id.to_owned(),
        actor_session_id: Some(session_id.to_owned()),
        tool_call_id: tool_call_id.map(str::to_owned),
        tool: tool.to_owned(),
        action: "fs.write".to_owned(),
        repo_root: repo_root_text,
        snapshot_hash: hash,
        files: files.to_vec(),
        mission_id: None,
    };
    if let Err(error) = runtime.emit(session_id, directory, payload).await {
        tracing::warn!(session = %session_id, %error, "failed to record mutation ledger event");
    }
}

fn mission_snapshot_hash(repo_root: &Path, ledger_files: &[String]) -> String {
    let mut files: Vec<String> = ledger_files
        .iter()
        .map(|file| normalize_relative(file))
        .filter(|file| !file.is_empty() && crate::turn::verify::is_code_file(file))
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
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

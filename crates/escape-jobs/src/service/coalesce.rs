//! Coalescing key construction and lookup of an active command job to reuse.

use crate::types::{Job, JobKind, JobState};

use super::State;

/// Finds an active command job matching `key`, subscribing `session` when given.
pub(super) fn coalesced_target(
    state: &mut State,
    key: Option<&CoalesceKey>,
    owner_session: Option<&str>,
    notify_session: Option<&str>,
) -> Option<Job> {
    let key = key?;
    let id = state
        .jobs
        .iter()
        .find(|(_, entry)| {
            entry.coalesce.as_ref() == Some(key)
                && entry.job.kind == JobKind::Command
                && matches!(entry.job.state, JobState::Queued | JobState::Running)
        })
        .map(|(id, _)| id.clone())?;
    let entry = state.jobs.get_mut(&id)?;
    let mut added = false;
    for session in [owner_session, notify_session].into_iter().flatten() {
        if !entry.job.subscribers.iter().any(|known| known == session) {
            entry.job.subscribers.push(session.to_owned());
            entry.suppressed_sessions.remove(session);
            added = true;
        }
    }
    let snapshot = entry.job.clone();
    if added {
        entry.sender.send_replace(snapshot.clone());
    }
    Some(snapshot)
}

/// Builds the coalescing key when `tree_rev` is present and non-empty.
pub(super) fn coalesce_key(
    lane: &str,
    command: &str,
    cwd: &std::path::Path,
    tree_rev: Option<&str>,
) -> Option<CoalesceKey> {
    let tree_rev = tree_rev.map(str::trim).filter(|rev| !rev.is_empty())?;
    Some(CoalesceKey {
        lane: lane.to_owned(),
        command: normalize_command(command),
        cwd: cwd.to_path_buf(),
        tree_rev: tree_rev.to_owned(),
    })
}

/// Coalescing key: `(lane, normalized command, cwd, tree_rev)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct CoalesceKey {
    lane: String,
    command: String,
    cwd: std::path::PathBuf,
    tree_rev: String,
}

pub(super) fn normalize_command(command: &str) -> String {
    let mut normalized = String::with_capacity(command.len());
    for character in command.chars() {
        if character == ' ' || character == '\t' {
            if !normalized.is_empty() && !normalized.ends_with(' ') {
                normalized.push(' ');
            }
        } else {
            normalized.push(character);
        }
    }
    let trimmed = normalized.trim();
    let without_semicolon = trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end();
    without_semicolon.to_owned()
}

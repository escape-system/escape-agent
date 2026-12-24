use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use escape_types::{VerifyScope, VerifyStatus};
use serde_json::Value;

use crate::Runtime;

use super::repo::{RepoFileGroup, snapshot_hash};

/// A run of unverified code in one repository, derived from the durable ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct UnverifiedState {
    pub(in crate::turn) repo_root: String,
    pub(in crate::turn) snapshot_hash: String,
    pub(in crate::turn) files: Vec<String>,
    pub(in crate::turn) unverified_files: Vec<String>,
    pub(in crate::turn) failed_verifications: Vec<String>,
    pub(in crate::turn) degraded_verifications: Vec<String>,
    pub(in crate::turn) blocker_key: String,
    pub(in crate::turn) edited_by_self: bool,
}

/// Records a durable `mutation.recorded` event for each repository group and
/// returns the events' repo roots. The caller keeps the legacy in-memory
/// reliability hook for goal linkage compatibility.
pub(in crate::turn) async fn record_mutation_groups(
    runtime: &Runtime,
    session_id: &str,
    directory: &str,
    tool: &str,
    groups: &[RepoFileGroup],
) {
    let store = &runtime.inner.config.store;
    for group in groups {
        if group.files.is_empty() {
            continue;
        }
        let repo_root = group.repo_root.to_string_lossy().into_owned();
        let existing = store
            .list_mutations(&repo_root, 500)
            .await
            .unwrap_or_default();
        let mut ledger_files: Vec<String> =
            existing.into_iter().flat_map(|row| row.files).collect();
        ledger_files.extend(group.files.iter().cloned());
        let hash = snapshot_hash(&group.repo_root, &ledger_files, &[]);
        let payload = escape_types::payload::MutationRecorded {
            session_id: session_id.to_owned(),
            actor_session_id: None,
            tool_call_id: None,
            tool: tool.to_owned(),
            action: "fs.write".to_owned(),
            repo_root,
            snapshot_hash: hash,
            files: group.files.clone(),
            mission_id: None,
        };
        if let Err(error) = runtime.emit(session_id, directory, payload).await {
            tracing::warn!(session = %session_id, %error, "failed to record mutation ledger event");
        }
    }
}

/// Durable verification observation recorded from a completed shell/job/lane
/// tool or metadata override.
pub(in crate::turn) struct VerificationObservation {
    pub(in crate::turn) command: String,
    pub(in crate::turn) workdir: Option<String>,
    pub(in crate::turn) repo_root: Option<String>,
    pub(in crate::turn) snapshot_hash: Option<String>,
    pub(in crate::turn) scope: Option<VerifyScope>,
    pub(in crate::turn) paths: Option<Vec<String>>,
    pub(in crate::turn) recipe_id: Option<String>,
    pub(in crate::turn) job_id: Option<String>,
    pub(in crate::turn) tool_call_id: Option<String>,
    pub(in crate::turn) source: String,
    pub(in crate::turn) status: VerifyStatus,
    pub(in crate::turn) exit_code: Option<i32>,
    pub(in crate::turn) duration_ms: Option<u64>,
    pub(in crate::turn) failure_signature: Option<String>,
}

impl Runtime {
    /// Resolves repo root/snapshot and emits a durable `verification.recorded`
    /// event. Returns the emitted repo root and snapshot hash when recorded.
    pub(in crate::turn) async fn record_verification_observation(
        &self,
        session_id: &str,
        observation: VerificationObservation,
    ) -> Option<(String, String)> {
        let session_dir = self.resolve_session_directory(session_id).await;
        let workdir = super::repo::command_workdir(
            Path::new(&session_dir),
            observation.workdir.as_deref(),
            &observation.command,
        );
        let root = super::repo::resolve_repo_root(
            Path::new(&session_dir),
            &workdir,
            &[],
            observation.repo_root.as_deref(),
        )?;
        let repo_root = root.to_string_lossy().into_owned();
        let store = &self.inner.config.store;
        let snapshot_hash = if let Some(hash) = observation
            .snapshot_hash
            .filter(|value| !value.trim().is_empty())
        {
            hash
        } else {
            let rows = store
                .list_mutations(&repo_root, 500)
                .await
                .unwrap_or_default();
            let ledger_files: Vec<String> = rows.into_iter().flat_map(|row| row.files).collect();
            snapshot_hash(&root, &ledger_files, &[])
        };
        let root_id = self.session_root_id(session_id).await;
        let scope = observation.scope.unwrap_or(if root_id == session_id {
            VerifyScope::Root
        } else {
            VerifyScope::Subtree
        });
        let status = observation.status;
        let failure_signature = if matches!(status, VerifyStatus::Passed) {
            None
        } else {
            observation.failure_signature.or_else(|| {
                Some(failure_signature(
                    status,
                    observation.exit_code,
                    &observation.command,
                ))
            })
        };
        let payload = escape_types::payload::VerificationRecorded {
            session_id: session_id.to_owned(),
            id: escape_types::VerificationId::new(),
            repo_root: repo_root.clone(),
            snapshot_hash: snapshot_hash.clone(),
            scope,
            paths: observation.paths,
            command: observation.command,
            recipe_id: observation.recipe_id,
            job_id: observation.job_id,
            tool_call_id: observation.tool_call_id,
            source: observation.source,
            status,
            exit_code: observation.exit_code,
            duration_ms: observation.duration_ms,
            failure_signature,
        };
        if let Err(error) = self.emit(session_id, &session_dir, payload).await {
            tracing::warn!(session = %session_id, %error, "failed to record verification ledger event");
            return None;
        }
        Some((repo_root, snapshot_hash))
    }

    /// Returns derived unverified repository states for `session_id`'s tree.
    pub(in crate::turn) async fn derived_unverified_states(
        &self,
        session_id: &str,
    ) -> Vec<UnverifiedState> {
        self.derived_unverified_states_scoped(session_id, false)
            .await
    }

    /// Returns derived unverified repository states relevant to turn-end
    /// `verify_on_stop` nudges: root sessions check the session tree's
    /// mutations, while child/subagent sessions only check code files they
    /// edited themselves (so docs-only workers are never nudged for other
    /// workers' code edits).
    pub(in crate::turn) async fn derived_unverified_states_for_stop(
        &self,
        session_id: &str,
    ) -> Vec<UnverifiedState> {
        let root_id = self.session_root_id(session_id).await;
        let scope_to_self = root_id != session_id;
        self.derived_unverified_states_scoped(session_id, scope_to_self)
            .await
    }

    async fn derived_unverified_states_scoped(
        &self,
        session_id: &str,
        scope_to_self: bool,
    ) -> Vec<UnverifiedState> {
        let root_id = self.session_root_id(session_id).await;
        let tree_ids: HashSet<String> = self
            .collect_tree_session_ids(&root_id)
            .await
            .into_iter()
            .collect();
        let store = &self.inner.config.store;
        let repo_roots = if scope_to_self {
            let self_set: HashSet<String> = std::iter::once(session_id.to_owned()).collect();
            self.tree_repo_roots(&self_set).await
        } else {
            self.tree_repo_roots(&tree_ids).await
        };
        let mut states = Vec::new();
        for repo_root in repo_roots {
            let rows = store
                .list_mutations(&repo_root, 500)
                .await
                .unwrap_or_default();
            // Keep snapshot hashing over the repository's ledger files so the
            // hash matches `record_mutation_groups`, `record_verification_observation`,
            // and `verification_snapshot_hash`.
            let all_repo_files: Vec<String> = rows
                .iter()
                .flat_map(|row| row.files.iter())
                .filter(|file| !file.is_empty())
                .cloned()
                .collect();
            let owned_rows: Vec<_> = rows
                .into_iter()
                .filter(|row| {
                    if scope_to_self {
                        row.session_id == session_id || row.actor_session_id == session_id
                    } else {
                        tree_ids.contains(&row.session_id)
                            || tree_ids.contains(&row.actor_session_id)
                    }
                })
                .collect();
            let edited_by_self = owned_rows
                .iter()
                .any(|row| row.session_id == session_id || row.actor_session_id == session_id);
            let mut files: Vec<String> = owned_rows
                .into_iter()
                .flat_map(|row| row.files)
                .filter(|file| !file.is_empty())
                .collect();
            files.sort();
            files.dedup();
            if files.is_empty() {
                continue;
            }
            let current_hash = snapshot_hash(Path::new(&repo_root), &all_repo_files, &[]);
            let verifications = store
                .list_verifications(Some(&repo_root), Some(&current_hash), None, 500)
                .await
                .unwrap_or_default();
            let tree_rows: Vec<_> = verifications
                .into_iter()
                .filter(|row| tree_ids.contains(&row.session_id))
                .collect();
            let passed: Vec<_> = tree_rows
                .iter()
                .filter(|row| row.status == VerifyStatus::Passed.as_str())
                .collect();
            let unverified_files: Vec<String> = files
                .iter()
                .filter(|file| !passed.iter().any(|row| covers(row, file)))
                .cloned()
                .collect();
            let covers_all = passed
                .iter()
                .any(|row| row.scope == "root" || files.iter().all(|file| covers(row, file)));
            let mut failed: Vec<String> = Vec::new();
            for row in tree_rows
                .iter()
                .filter(|row| matches!(row.status.as_str(), "failed" | "timeout"))
            {
                let superseded = passed.iter().any(|ok| {
                    ok.created >= row.created && (covers_all || ok.command == row.command)
                });
                if superseded {
                    continue;
                }
                let key = row
                    .failure_signature
                    .clone()
                    .unwrap_or_else(|| failure_signature_legacy(&row.command));
                if !failed.iter().any(|existing| existing == &key) {
                    failed.push(key);
                }
            }
            let mut degraded: Vec<String> = Vec::new();
            for row in tree_rows
                .iter()
                .filter(|row| row.status == VerifyStatus::Degraded.as_str())
            {
                let superseded = passed.iter().any(|ok| {
                    ok.created >= row.created && (covers_all || ok.command == row.command)
                });
                if superseded {
                    continue;
                }
                let key = row
                    .failure_signature
                    .clone()
                    .unwrap_or_else(|| failure_signature_degraded(&row.command));
                if !degraded.iter().any(|existing| existing == &key) {
                    degraded.push(key);
                }
            }
            failed.sort();
            degraded.sort();
            if unverified_files.is_empty() && failed.is_empty() && degraded.is_empty() {
                continue;
            }
            let blocker_key = build_blocker_key(&failed, &degraded, &unverified_files);
            states.push(UnverifiedState {
                repo_root,
                snapshot_hash: current_hash,
                files,
                unverified_files,
                failed_verifications: failed,
                degraded_verifications: degraded,
                blocker_key,
                edited_by_self,
            });
        }
        states.sort_by(|a, b| a.repo_root.cmp(&b.repo_root));
        states
    }

    async fn tree_repo_roots(&self, tree_ids: &HashSet<String>) -> BTreeSet<String> {
        const TERMINALS: [&str; 3] = [
            "session.execution.succeeded",
            "session.execution.failed",
            "session.execution.interrupted",
        ];
        let store = &self.inner.config.store;
        let mut roots = BTreeSet::new();
        for session_id in tree_ids {
            for kind in ["mutation.recorded", "verification.recorded"] {
                if let Ok(events) = store
                    .events_in_open_window(session_id, &TERMINALS, kind)
                    .await
                {
                    collect_event_roots(&events, &mut roots);
                }
            }
            if let Ok(rows) = store
                .list_verifications(None, None, Some(session_id), 200)
                .await
            {
                for row in rows {
                    if !row.repo_root.trim().is_empty() {
                        roots.insert(row.repo_root);
                    }
                }
            }
            let directory = self.resolve_session_directory(session_id).await;
            if let Some(root) = super::repo::resolve_repo_root(
                Path::new(&directory),
                Path::new(&directory),
                &[],
                None,
            ) {
                roots.insert(root.to_string_lossy().into_owned());
            }
        }
        roots
    }
}

fn collect_event_roots(events: &[escape_store::StoredEvent], roots: &mut BTreeSet<String>) {
    for event in events {
        if let Some(root) = event.data.get("repoRoot").and_then(Value::as_str)
            && !root.trim().is_empty()
        {
            roots.insert(root.to_owned());
        }
    }
}

fn covers(row: &escape_store::VerificationRecordRow, file: &str) -> bool {
    if row.status != VerifyStatus::Passed.as_str() {
        return false;
    }
    match row.scope.as_str() {
        "root" => true,
        "subtree" | "paths" => match row.paths.as_deref() {
            Some(paths) if !paths.is_empty() => {
                paths.iter().any(|pattern| path_covers(pattern, file))
            }
            _ => true,
        },
        _ => false,
    }
}

fn path_covers(pattern: &str, file: &str) -> bool {
    let pattern = pattern
        .trim()
        .trim_start_matches("./")
        .trim_end_matches('/');
    if pattern.is_empty() {
        return false;
    }
    let file = file.trim().trim_start_matches("./");
    if pattern.contains(['*', '?', '[']) {
        return glob_match(pattern, file);
    }
    file == pattern || file.starts_with(&format!("{pattern}/"))
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = text.chars().collect();
    glob_match_at(&p, &s)
}

fn glob_match_at(p: &[char], s: &[char]) -> bool {
    if p.is_empty() {
        return s.is_empty();
    }
    if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
        return glob_match_at(&p[2..], s) || (!s.is_empty() && glob_match_at(p, &s[1..]));
    }
    match p[0] {
        '*' => {
            glob_match_at(&p[1..], s) || (!s.is_empty() && s[0] != '/' && glob_match_at(p, &s[1..]))
        }
        '?' => !s.is_empty() && s[0] != '/' && glob_match_at(&p[1..], &s[1..]),
        ch => !s.is_empty() && s[0] == ch && glob_match_at(&p[1..], &s[1..]),
    }
}

fn failure_signature(status: VerifyStatus, exit: Option<i32>, command: &str) -> String {
    format!(
        "{}:exit={}:cmd={}",
        status.as_str(),
        exit.map_or_else(|| "none".to_owned(), |code| code.to_string()),
        short_command(command)
    )
}

fn failure_signature_legacy(command: &str) -> String {
    format!("failed:cmd={}", short_command(command))
}

fn failure_signature_degraded(command: &str) -> String {
    format!("degraded:cmd={}", short_command(command))
}

const MAX_RAW_BLOCKER_KEY_LEN: usize = 256;

fn build_blocker_key(
    failed: &[String],
    degraded: &[String],
    unverified_files: &[String],
) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let (prefix, joined) = if !failed.is_empty() {
        ("failed", failed.join("|"))
    } else if !degraded.is_empty() {
        ("degraded", degraded.join("|"))
    } else {
        ("unverified", unverified_files.join(","))
    };
    let raw = format!("{prefix}:{joined}");
    if raw.len() <= MAX_RAW_BLOCKER_KEY_LEN {
        return raw;
    }
    let digest = Sha256::digest(raw.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{prefix}:sha256:{hex}")
}

fn short_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(in crate::turn) async fn record_verification_nudge(
    runtime: &Runtime,
    session_id: &str,
    directory: &str,
    state: &UnverifiedState,
) -> Option<u32> {
    const MAX_NUDGES: u32 = 2;
    let store = &runtime.inner.config.store;
    let count = store
        .nudge_count(
            session_id,
            &state.repo_root,
            &state.snapshot_hash,
            &state.blocker_key,
        )
        .await
        .unwrap_or(0);
    if count >= MAX_NUDGES {
        return None;
    }
    let next = count.saturating_add(1);
    let now = escape_types::now_millis();
    if let Err(error) = store
        .bump_nudge(
            session_id,
            &state.repo_root,
            &state.snapshot_hash,
            &state.blocker_key,
            next,
            now,
        )
        .await
    {
        tracing::warn!(session = %session_id, %error, "failed to bump verification nudge counter");
        return None;
    }
    let payload = escape_types::payload::VerificationNudge {
        session_id: session_id.to_owned(),
        repo_root: state.repo_root.clone(),
        snapshot_hash: state.snapshot_hash.clone(),
        blocker_key: state.blocker_key.clone(),
        count: next,
    };
    if let Err(error) = runtime.emit(session_id, directory, payload).await {
        tracing::warn!(session = %session_id, %error, "failed to emit verification nudge event");
        return None;
    }
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(status: VerifyStatus) -> escape_store::VerificationRecordRow {
        escape_store::VerificationRecordRow {
            id: "ver_1".to_owned(),
            created: 100,
            session_id: "ses_1".to_owned(),
            actor_agent: None,
            repo_root: "/repo".to_owned(),
            snapshot_hash: "snap".to_owned(),
            scope: "root".to_owned(),
            paths: None,
            command: "cargo check".to_owned(),
            recipe_id: None,
            job_id: None,
            tool_call_id: None,
            source: "shell".to_owned(),
            status: status.as_str().to_owned(),
            exit_code: Some(0),
            duration_ms: Some(10),
            failure_signature: None,
            event_id: None,
            mission_id: None,
        }
    }

    #[test]
    fn degraded_status_never_covers_files_and_keeps_distinct_signature() {
        assert!(!covers(&row(VerifyStatus::Degraded), "src/lib.rs"));
        assert!(covers(&row(VerifyStatus::Passed), "src/lib.rs"));
        assert_eq!(
            failure_signature(VerifyStatus::Degraded, Some(0), "cargo   check"),
            "degraded:exit=0:cmd=cargo check"
        );
        assert_ne!(
            failure_signature(VerifyStatus::Degraded, Some(0), "cargo check"),
            failure_signature(VerifyStatus::Failed, Some(0), "cargo check")
        );
    }

    #[test]
    fn blocker_key_stays_verbatim_when_short_and_hashes_when_large() {
        assert_eq!(
            build_blocker_key(&[], &[], &["src/main.rs".to_owned()]),
            "unverified:src/main.rs"
        );
        let many: Vec<String> = (0..40)
            .map(|idx| format!("crates/pkg/src/module_{idx:02}.rs"))
            .collect();
        let hashed = build_blocker_key(&[], &[], &many);
        assert!(hashed.starts_with("unverified:sha256:"), "{hashed}");
        assert_eq!(hashed.len(), "unverified:sha256:".len() + 64);
        assert_eq!(hashed, build_blocker_key(&[], &[], &many));
    }
}

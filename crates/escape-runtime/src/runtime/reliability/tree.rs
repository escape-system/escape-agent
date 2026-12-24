use std::collections::{HashSet, VecDeque};

use escape_jobs::{JobKind, JobState};
use escape_observer::GoalJobSummary;
use escape_types::{VerifyStatus, now_millis};
use serde_json::Value;

use super::state::VerificationIssue;
use crate::Runtime;
use crate::turn::verify;

fn is_fmt_only_check(command: &str) -> bool {
    let segments = verify::split_shell_segments(command);
    if segments.is_empty() {
        return false;
    }
    segments.iter().all(|segment| {
        let lower = segment.trim().to_ascii_lowercase();
        lower.contains("cargo fmt")
            || lower.contains("rustfmt")
            || (lower.contains("prettier") && lower.contains("--check"))
            || (lower.contains("biome format") && !lower.contains("--write"))
    })
}

fn verification_family(command: &str) -> String {
    let normalized = command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    if tokens.is_empty() {
        return String::new();
    }
    // Extract package scope (`-p <pkg>` / `--package <pkg>`) so passing
    // `cargo test -p alpha` never clears a failed `cargo test -p beta`.
    let mut pkg: Option<&str> = None;
    let mut i = 0;
    while i < tokens.len() {
        if matches!(tokens[i], "-p" | "--package") && i + 1 < tokens.len() {
            pkg = Some(tokens[i + 1]);
            break;
        }
        if let Some(rest) = tokens[i].strip_prefix("--package=") {
            pkg = Some(rest);
            break;
        }
        i += 1;
    }
    let head = if tokens.len() >= 2
        && matches!(
            tokens[0],
            "cargo" | "npm" | "pnpm" | "bun" | "yarn" | "go" | "python" | "python3"
        ) {
        format!("{} {}", tokens[0], tokens[1])
    } else {
        tokens[0].to_owned()
    };
    match pkg {
        Some(pkg) => format!("{head} -p {pkg}"),
        None => head,
    }
}

fn same_verification_family(failed_cmd: &str, passing_cmd: &str) -> bool {
    let fail_fam = verification_family(failed_cmd);
    let pass_fam = verification_family(passing_cmd);
    if fail_fam.is_empty() || pass_fam.is_empty() {
        return false;
    }
    if fail_fam == pass_fam {
        return true;
    }
    // An unscoped passing check (e.g. `cargo test --workspace`) clears scoped
    // failures of the exact same command head (e.g. `cargo test -p alpha`).
    if let Some((fail_head, _)) = fail_fam.split_once(" -p ") {
        return !pass_fam.contains(" -p ") && pass_fam == fail_head;
    }
    false
}

impl Runtime {
    /// Resolves the root session id for `session_id`, falling back to `session_id`.
    pub(crate) async fn session_root_id(&self, session_id: &str) -> String {
        self.inner
            .config
            .store
            .session_node(session_id)
            .await
            .ok()
            .flatten()
            .map_or_else(|| session_id.to_owned(), |node| node.root_id)
    }

    /// Collects `root_id` and every descendant or peer coordinator in its tree.
    pub(crate) async fn collect_tree_session_ids(&self, root_id: &str) -> Vec<String> {
        let store = &self.inner.config.store;
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();
        let mut queue = VecDeque::from([root_id.to_owned()]);
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            ordered.push(id.clone());
            if let Ok(peers) = store.peers(&id).await {
                for peer in peers {
                    if !seen.contains(&peer.id) {
                        queue.push_back(peer.id);
                    }
                }
            }
            if let Ok(children) = store.children(&id).await {
                for child in children {
                    if !seen.contains(&child.id) {
                        queue.push_back(child.id);
                    }
                }
            }
        }
        ordered
    }

    /// Records modified code files anywhere in `session_id`'s tree.
    pub(crate) async fn record_session_mutation(&self, session_id: &str, files: &[String]) {
        if files.is_empty() {
            return;
        }
        let root_id = self.session_root_id(session_id).await;
        self.record_tree_mutation(&root_id, files);
    }

    /// Records modified code files against `root_id`.
    pub fn record_tree_mutation(&self, root_id: &str, files: &[String]) {
        let code_files: Vec<String> = files
            .iter()
            .filter(|p| verify::is_code_file(p))
            .cloned()
            .collect();
        if code_files.is_empty() {
            return;
        }
        let now = now_millis();
        let mut state = self.inner.reliability.lock().expect("reliability state");
        let entry = state.mutations.entry(root_id.to_owned()).or_default();
        for file in code_files {
            entry.unverified_files.insert(file);
        }
        entry.last_mutation_ms = entry.last_mutation_ms.max(now);
    }

    /// Records a typed verification status for `session_id`'s tree.
    pub(crate) async fn record_session_verification_status(
        &self,
        session_id: &str,
        command: &str,
        status: VerifyStatus,
        exit: Option<i32>,
    ) {
        let root_id = self.session_root_id(session_id).await;
        self.record_tree_verification_status(&root_id, command, status, exit);
    }

    /// Records a verification run against `root_id`.
    pub fn record_tree_verification(
        &self,
        root_id: &str,
        command: &str,
        ok: bool,
        exit: Option<i32>,
    ) {
        let status = if ok {
            VerifyStatus::Passed
        } else {
            VerifyStatus::Failed
        };
        self.record_tree_verification_status(root_id, command, status, exit);
    }

    /// Records a typed verification status against `root_id`.
    ///
    /// [`VerifyStatus::Degraded`] never clears unverified files and is kept
    /// distinct from hard failures so callers know optional verifiers were
    /// skipped or unavailable.
    ///
    /// A passing formatting-only check (e.g. `cargo fmt --check`) never clears
    /// `unverified_files` or unrelated failing checks; a passing verification
    /// clears only matching failed/degraded entries from the same command family.
    pub fn record_tree_verification_status(
        &self,
        root_id: &str,
        command: &str,
        status: VerifyStatus,
        exit: Option<i32>,
    ) {
        if !verify::is_verification_command(command) {
            return;
        }
        let now = now_millis();
        let mut state = self.inner.reliability.lock().expect("reliability state");
        let entry = state.mutations.entry(root_id.to_owned()).or_default();
        match status {
            VerifyStatus::Passed => {
                entry.last_verified_ms = entry.last_verified_ms.max(now);
                if !is_fmt_only_check(command) {
                    entry.unverified_files.clear();
                }
                entry
                    .failed_verifications
                    .retain(|issue| !same_verification_family(&issue.command, command));
                entry
                    .degraded_verifications
                    .retain(|issue| !same_verification_family(&issue.command, command));
            }
            VerifyStatus::Degraded => {
                let short_cmd: String = command.trim().chars().take(90).collect();
                let exit_label = exit.map_or_else(|| "err".to_owned(), |c| c.to_string());
                let label = format!("degraded verification `{short_cmd}` (exit={exit_label})");
                entry.degraded_verifications.retain(|x| x.label != label);
                entry.degraded_verifications.push(VerificationIssue {
                    command: command.to_owned(),
                    label,
                    at_ms: now,
                });
                if entry.degraded_verifications.len() > 5 {
                    let drop_count = entry.degraded_verifications.len() - 5;
                    entry.degraded_verifications.drain(0..drop_count);
                }
            }
            VerifyStatus::Failed | VerifyStatus::Timeout | VerifyStatus::Cancelled => {
                let short_cmd: String = command.trim().chars().take(90).collect();
                let exit_label = exit.map_or_else(|| "err".to_owned(), |c| c.to_string());
                let label = format!("failed verification `{short_cmd}` (exit={exit_label})");
                entry.failed_verifications.retain(|x| x.label != label);
                entry.failed_verifications.push(VerificationIssue {
                    command: command.to_owned(),
                    label,
                    at_ms: now,
                });
                if entry.failed_verifications.len() > 5 {
                    let drop_count = entry.failed_verifications.len() - 5;
                    entry.failed_verifications.drain(0..drop_count);
                }
            }
            VerifyStatus::Queued | VerifyStatus::Running => {}
        }
    }

    /// Joins in-memory tree mutation state with persisted/live `escape-jobs` verification state.
    pub async fn collect_tree_goal_linkage(
        &self,
        root_id: &str,
    ) -> (Vec<GoalJobSummary>, Vec<String>) {
        let tree_ids: Vec<String> = self.collect_tree_session_ids(root_id).await;

        let tree_jobs = if let Some(jobs) = self.jobs() {
            jobs.jobs_for_sessions(&tree_ids, true).await
        } else {
            Vec::new()
        };

        let passing_jobs: Vec<(i64, &str)> = tree_jobs
            .iter()
            .filter(|job| {
                job.kind == JobKind::Command
                    && verify::is_verification_command(&job.command)
                    && matches!(job.state, JobState::Succeeded { exit: 0 })
                    && !verify::metadata_is_degraded(job.metadata.as_ref())
            })
            .map(|job| {
                (
                    job.finished_ms.unwrap_or(job.queued_ms),
                    job.command.as_str(),
                )
            })
            .collect();

        let mut state = self.inner.reliability.lock().expect("reliability state");
        let entry = state.mutations.entry(root_id.to_owned()).or_default();
        for &(finished, cmd) in &passing_jobs {
            if finished > entry.last_mutation_ms && !is_fmt_only_check(cmd) {
                entry.last_verified_ms = entry.last_verified_ms.max(finished);
                entry.unverified_files.clear();
            }
            entry.failed_verifications.retain(|issue| {
                !(finished >= issue.at_ms && same_verification_family(&issue.command, cmd))
            });
            entry.degraded_verifications.retain(|issue| {
                !(finished >= issue.at_ms && same_verification_family(&issue.command, cmd))
            });
        }

        let mut unverified: Vec<String> = entry.unverified_files.iter().cloned().collect();
        for fail in &entry.failed_verifications {
            if !unverified.contains(&fail.label) {
                unverified.push(fail.label.clone());
            }
        }
        for degraded in &entry.degraded_verifications {
            if !unverified.contains(&degraded.label) {
                unverified.push(degraded.label.clone());
            }
        }
        drop(state);

        for job in &tree_jobs {
            if job.kind == JobKind::Command && verify::is_verification_command(&job.command) {
                let finished = job.finished_ms.unwrap_or(job.queued_ms);
                let superseded = passing_jobs.iter().any(|&(pass_ms, pass_cmd)| {
                    pass_ms >= finished && same_verification_family(&job.command, pass_cmd)
                });
                if !superseded {
                    if let JobState::Failed { exit, .. } = job.state {
                        let short_cmd: String = job.command.trim().chars().take(90).collect();
                        let label = format!("failed job `{}` `{short_cmd}` (exit={exit})", job.id);
                        if !unverified.contains(&label) {
                            unverified.push(label);
                        }
                    } else if matches!(job.state, JobState::Succeeded { exit: 0 })
                        && verify::metadata_is_degraded(job.metadata.as_ref())
                    {
                        let short_cmd: String = job.command.trim().chars().take(90).collect();
                        let label = format!("degraded job `{}` `{short_cmd}` (exit=0)", job.id);
                        if !unverified.contains(&label) {
                            unverified.push(label);
                        }
                    }
                }
            }
        }

        let mut sorted_jobs = tree_jobs;
        sorted_jobs.sort_by_key(|job| std::cmp::Reverse(job.queued_ms));
        let summaries = sorted_jobs
            .into_iter()
            .filter(|j| !matches!(j.state, JobState::Merged { .. }))
            .take(16)
            .map(|job| {
                let (state_label, exit) = match &job.state {
                    JobState::Succeeded { exit } | JobState::Failed { exit, .. } => {
                        (job.state.label().to_owned(), Some(*exit))
                    }
                    _ => (job.state.label().to_owned(), None),
                };
                let cmd = if job.command.is_empty() {
                    job.label.unwrap_or_else(|| job.kind.label().to_owned())
                } else {
                    job.command
                };
                GoalJobSummary {
                    id: job.id,
                    lane: job.lane,
                    command: cmd,
                    state: state_label,
                    exit,
                }
            })
            .collect();

        (summaries, unverified)
    }

    pub(crate) async fn resolve_session_directory(&self, session_id: &str) -> String {
        self.inner
            .config
            .store
            .get_session(session_id)
            .await
            .ok()
            .flatten()
            .and_then(|s| {
                s.pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| ".".to_owned())
    }
}

trait JobKindExt {
    fn label(&self) -> &'static str;
}

impl JobKindExt for JobKind {
    fn label(&self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Prompt => "prompt",
            Self::Restart => "restart",
            Self::Deploy => "deploy",
        }
    }
}

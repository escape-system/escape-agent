//! Boot reattachment of verification watchers for persisted `queued`/`running`
//! verification rows (`docs/34-mission-runtime.md` §5.3.2).
//!
//! Runs after `JobService::restore` and the C1b running-row reconciliation.
//! Rows whose job id has no live/restored job row are left untouched.

use std::collections::HashSet;
use std::sync::Arc;

use escape_types::{VerificationId, VerifyStatus};
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

use super::recipe::{self, scope_from_wire};
use super::watcher::VerificationWatchSpec;

impl Runtime {
    /// Spawns watchers for every `queued`/`running` verification row whose job
    /// exists in the restored/attached job service.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn reattach_verification_watchers(
        &self,
        sessions: &[Value],
    ) -> Result<(), RuntimeError> {
        let Some(jobs) = self.jobs() else {
            return Ok(());
        };
        let store = &self.inner.config.store;
        let mut seen = HashSet::new();
        for session in sessions {
            let Some(session_id) = session.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !seen.insert(session_id.to_owned()) {
                continue;
            }
            let rows = store
                .list_verifications(None, None, Some(session_id), 500)
                .await?;
            for row in rows {
                if !matches!(row.status.as_str(), "queued" | "running") {
                    continue;
                }
                let Some(job_id) = row
                    .job_id
                    .as_deref()
                    .filter(|job_id| !job_id.trim().is_empty())
                else {
                    continue;
                };
                let Some(job) = jobs.job(job_id).await else {
                    if !row.id.trim().is_empty() && !row.repo_root.trim().is_empty() {
                        let spec = VerificationWatchSpec {
                            session_id: row.session_id.clone(),
                            verification_id: VerificationId::from_wire(row.id.clone()),
                            repo_root: row.repo_root.clone(),
                            snapshot_hash: row.snapshot_hash.clone(),
                            scope: scope_from_wire(&row.scope),
                            paths: row.paths.clone(),
                            recipe_id: row.recipe_id.clone(),
                            job_id: job_id.to_owned(),
                            command: row.command.clone(),
                            timeout_ms: super::watcher::DEFAULT_TIMEOUT_MS,
                            started_emitted: row.status == VerifyStatus::Running.as_str(),
                        };
                        self.emit_verification_recorded(
                            &spec,
                            VerifyStatus::Degraded,
                            None,
                            None,
                            Some("restart:job_missing".to_owned()),
                        )
                        .await;
                    }
                    continue;
                };
                let meta = recipe::parse_verification_job_metadata(job.metadata.as_ref());
                let raw_id = if row.id.trim().is_empty() {
                    meta.as_ref()
                        .and_then(|meta| meta.verification_id.clone())
                        .unwrap_or_default()
                } else {
                    row.id.clone()
                };
                if raw_id.trim().is_empty() {
                    continue;
                }
                let repo_root = if row.repo_root.trim().is_empty() {
                    meta.as_ref()
                        .and_then(|meta| meta.repo_root.clone())
                        .unwrap_or_default()
                } else {
                    row.repo_root.clone()
                };
                if repo_root.trim().is_empty() {
                    continue;
                }
                let snapshot_hash = if row.snapshot_hash.trim().is_empty() {
                    meta.as_ref()
                        .and_then(|meta| meta.snapshot_hash.clone())
                        .unwrap_or_default()
                } else {
                    row.snapshot_hash.clone()
                };
                let command = if row.command.trim().is_empty() {
                    meta.as_ref()
                        .and_then(|meta| meta.command.clone())
                        .unwrap_or_else(|| job.command.clone())
                } else {
                    row.command.clone()
                };
                let timeout_ms = meta
                    .as_ref()
                    .and_then(|meta| meta.timeout_ms)
                    .unwrap_or(super::watcher::DEFAULT_TIMEOUT_MS);
                let scope = if row.scope.trim().is_empty() {
                    meta.as_ref()
                        .and_then(|meta| meta.scope)
                        .unwrap_or(escape_types::VerifyScope::Root)
                } else {
                    scope_from_wire(&row.scope)
                };
                let paths = row
                    .paths
                    .clone()
                    .or_else(|| meta.as_ref().and_then(|meta| meta.paths.clone()));
                let recipe_id = row
                    .recipe_id
                    .clone()
                    .or_else(|| meta.as_ref().and_then(|meta| meta.recipe_id.clone()));
                let spec = VerificationWatchSpec {
                    session_id: row.session_id.clone(),
                    verification_id: VerificationId::from_wire(raw_id),
                    repo_root,
                    snapshot_hash,
                    scope,
                    paths,
                    recipe_id,
                    job_id: job_id.to_owned(),
                    command,
                    timeout_ms,
                    started_emitted: row.status == VerifyStatus::Running.as_str(),
                };
                self.spawn_verification_watcher(spec, Arc::clone(&jobs));
            }
        }
        Ok(())
    }
}

//! Async verification pipeline (`docs/34-mission-runtime.md` §5.3.2).
//!
//! Captures `repo_root` + `snapshot_hash` at enqueue, claims the
//! `mission_delivery` idempotency key, schedules a `JobKind::Command` on the
//! conveyor belt with verification metadata, and watches its lifecycle to emit
//! durable `verification.queued` / `verification.started` /
//! `verification.recorded` events.

use std::path::Path;

use escape_jobs::{JobKind, NewJob};
use escape_types::payload::VerificationQueued;
use escape_types::{VerificationId, VerificationRecipe, VerifyScope, now_millis};

use crate::runtime::{Runtime, RuntimeError};

use super::recipe::{self, scope_parts};
use super::watcher::VerificationWatchSpec;

/// Summary of one scheduled async verification run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedVerification {
    /// Durable verification id (`ver_…`).
    pub verification_id: VerificationId,
    /// Conveyor job id running the recipe.
    pub job_id: String,
    /// Repository root the evidence is scoped to.
    pub repo_root: String,
    /// Snapshot captured at enqueue.
    pub snapshot_hash: String,
    /// Recipe id.
    pub recipe_id: String,
    /// Coverage scope.
    pub scope: VerifyScope,
    /// Explicit path globs for `paths` scope.
    pub paths: Option<Vec<String>>,
}

impl Runtime {
    /// Computes the current repository snapshot hash from the durable mutation
    /// ledger (the same algorithm the verification ledger uses).
    pub async fn verification_snapshot_hash(&self, repo_root: &Path) -> String {
        let repo_root = super::repo::absolute_normalized(repo_root)
            .to_string_lossy()
            .into_owned();
        let rows = self
            .inner
            .config
            .store
            .list_mutations(&repo_root, 500)
            .await
            .unwrap_or_default();
        let files: Vec<String> = rows.into_iter().flat_map(|row| row.files).collect();
        super::repo::snapshot_hash(Path::new(&repo_root), &files, &[])
    }

    /// Returns `true` when a `queued` or `running` verification row exists for
    /// `(repo_root, snapshot_hash)`.
    pub async fn has_pending_verification(&self, repo_root: &str, snapshot_hash: &str) -> bool {
        self.inner
            .config
            .store
            .list_verifications(Some(repo_root), Some(snapshot_hash), None, 500)
            .await
            .is_ok_and(|rows| {
                rows.iter()
                    .any(|row| matches!(row.status.as_str(), "queued" | "running"))
            })
    }

    /// Enqueues one verification recipe for `(session_id, repo_root,
    /// snapshot_hash)`.
    ///
    /// Returns `Ok(None)` when the `verify:{mission}:{repo}:{snapshot}:{recipe}`
    /// idempotency key was already claimed by an earlier run.
    #[allow(clippy::too_many_lines)]
    pub async fn enqueue_verification_recipe(
        &self,
        session_id: &str,
        repo_root: &Path,
        recipe: &VerificationRecipe,
        snapshot_hash: &str,
    ) -> Result<Option<QueuedVerification>, RuntimeError> {
        if recipe.id.trim().is_empty() || recipe.command.trim().is_empty() {
            return Err(RuntimeError::Task(
                "verification recipe requires non-empty id and command".to_owned(),
            ));
        }
        let jobs = self.jobs().ok_or_else(|| {
            RuntimeError::Task("verification pipeline requires an attached job service".to_owned())
        })?;
        let repo_path = super::repo::absolute_normalized(repo_root);
        let repo_root_str = repo_path.to_string_lossy().into_owned();
        let snapshot_hash = if snapshot_hash.trim().is_empty() {
            self.verification_snapshot_hash(&repo_path).await
        } else {
            snapshot_hash.trim().to_owned()
        };
        let mission = self.ensure_active_mission(session_id, None).await?;
        let verification_id = VerificationId::new();
        let key = format!(
            "verify:{}:{}:{}:{}",
            mission.id, repo_root_str, snapshot_hash, recipe.id
        );
        // Fast pre-check so already-recorded recipes do not enqueue a throwaway
        // job; the authoritative idempotency claim runs AFTER enqueue succeeds
        // so a failed enqueue never permanently poisons `mission_delivery`.
        if let Ok(existing) = self
            .inner
            .config
            .store
            .list_verifications(Some(&repo_root_str), Some(&snapshot_hash), None, 200)
            .await
            && existing.iter().any(|row| {
                row.mission_id.as_deref() == Some(mission.id.as_str())
                    && row.recipe_id.as_deref() == Some(recipe.id.as_str())
                    && matches!(row.status.as_str(), "queued" | "running" | "passed")
            })
        {
            return Ok(None);
        }

        let cwd = match recipe
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
        {
            Some(relative) => super::repo::absolute_normalized(&repo_path.join(relative)),
            None => repo_path.clone(),
        };
        let (scope, paths) = scope_parts(&recipe.scope);
        let timeout_ms = recipe.timeout_ms_or_default();
        let command = recipe.command.clone();
        let job_command = recipe::command_with_env(&command, recipe.env.as_ref());
        let lane = escape_jobs::classify(&command, &cwd)
            .map_or_else(|| "default".to_owned(), |request| request.lane);
        let metadata = recipe::verification_job_metadata(
            &repo_root_str,
            &snapshot_hash,
            scope,
            paths.as_deref(),
            &recipe.id,
            verification_id.as_str(),
            timeout_ms,
            &command,
        );
        // Do not set `tree_rev` here: distinct recipes or missions sharing the
        // same command/cwd/snapshot must not coalesce onto the same job.
        let new_job = NewJob {
            kind: JobKind::Command,
            command: job_command,
            cwd,
            priority: 0,
            owner_session: Some(session_id.to_owned()),
            notify_session_id: Some(session_id.to_owned()),
            notify_on_finish: false,
            prompt: None,
            reason: Some(format!("verification recipe {}", recipe.id)),
            label: Some(format!("verify:{}", recipe.id)),
            tree_rev: None,
            depends_on: Vec::new(),
            hold: false,
            schedule: None,
        };
        // Claim idempotency atomically before enqueuing so concurrent calls
        // never create duplicate jobs; release the claim if enqueue fails so
        // retries are never permanently poisoned.
        let claimed = self
            .inner
            .config
            .store
            .claim_delivery(
                &key,
                &mission.id,
                "out",
                Some(session_id),
                verification_id.as_str(),
                now_millis(),
            )
            .await?;
        if !claimed {
            return Ok(None);
        }
        let enqueued = match jobs.enqueue_with_metadata(lane, new_job, metadata).await {
            Ok(enqueued) => enqueued,
            Err(error) => {
                let _ = self.inner.config.store.release_delivery(&key).await;
                return Err(RuntimeError::Task(format!(
                    "verification enqueue failed: {error}"
                )));
            }
        };
        let job_id = enqueued.id;
        let directory = self.resolve_session_directory(session_id).await;
        let payload = VerificationQueued {
            session_id: session_id.to_owned(),
            id: verification_id.clone(),
            repo_root: repo_root_str.clone(),
            snapshot_hash: snapshot_hash.clone(),
            scope,
            paths: paths.clone(),
            recipe_id: Some(recipe.id.clone()),
            job_id: Some(job_id.clone()),
        };
        self.emit(session_id, &directory, payload).await?;
        let spec = VerificationWatchSpec {
            session_id: session_id.to_owned(),
            verification_id: verification_id.clone(),
            repo_root: repo_root_str.clone(),
            snapshot_hash: snapshot_hash.clone(),
            scope,
            paths: paths.clone(),
            recipe_id: Some(recipe.id.clone()),
            job_id: job_id.clone(),
            command,
            timeout_ms,
            started_emitted: false,
        };
        self.spawn_verification_watcher(spec, jobs);
        Ok(Some(QueuedVerification {
            verification_id,
            job_id,
            repo_root: repo_root_str,
            snapshot_hash,
            recipe_id: recipe.id.clone(),
            scope,
            paths,
        }))
    }

    /// Auto-enqueues every async recipe configured for `repo_root` at
    /// `snapshot_hash`. Returns the newly queued runs (empty when no async
    /// recipe applies or all keys were already claimed).
    pub async fn auto_enqueue_verification(
        &self,
        session_id: &str,
        repo_root: &Path,
        snapshot_hash: &str,
    ) -> Result<Vec<QueuedVerification>, RuntimeError> {
        if self.jobs().is_none() {
            return Ok(Vec::new());
        }
        let recipes = recipe::recipes_for_repo(repo_root)
            .map_err(|error| RuntimeError::Task(format!("workspace manifest: {error}")))?;
        let mut queued = Vec::new();
        for recipe in recipes.into_iter().filter(|recipe| recipe.r#async) {
            if let Some(run) = self
                .enqueue_verification_recipe(session_id, repo_root, &recipe, snapshot_hash)
                .await?
            {
                queued.push(run);
            }
        }
        Ok(queued)
    }
}

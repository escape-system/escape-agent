use escape_jobs::{Job, JobKind, JobState, NewJob};
use escape_observer::RepairOutcome;
use escape_store::Delivery;
use serde_json::{Map, Value};

use crate::observer::retryable_tool;
use crate::runtime::{Runtime, RuntimeError};

use super::applied;
use super::refused;

impl Runtime {
    /// Ladder step 3: idempotent requeue for jobs and tool calls.
    ///
    /// Non-idempotent tools refuse the requeue and fall back to a durable
    /// `Notify`; the receipt stays a refusal with the fallback recorded in the
    /// detail.
    pub(super) async fn apply_requeue(
        &self,
        target: &str,
        note: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        if let Some(jobs) = self.jobs()
            && let Some(job) = jobs.job(target).await
        {
            return self.requeue_job(job, target, note).await;
        }
        self.requeue_tool_or_unknown(target, note).await
    }

    async fn requeue_job(
        &self,
        job: Job,
        target: &str,
        note: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let session = job
            .owner_session
            .clone()
            .or_else(|| job.notify_session_id.clone());
        let keys = Self::ladder_keys(target, session.as_deref().unwrap_or_default(), None, &[]);
        let Some(jobs) = self.jobs() else {
            return Ok(refused(format!(
                "requeue skipped: no job conveyor is configured for {target}"
            )));
        };
        if !job.state.is_terminal() {
            self.record_ladder_attempt(&keys);
            return Ok(applied(format!(
                "job {target} is already {}; requeue is idempotent",
                job.state.label()
            )));
        }
        match &job.state {
            JobState::Failed { .. } | JobState::Cancelled => {}
            JobState::Succeeded { .. } => {
                return Ok(refused(format!(
                    "requeue skipped: job {target} already succeeded"
                )));
            }
            JobState::Merged { target_id } => {
                return Ok(refused(format!(
                    "requeue skipped: job {target} was merged into {target_id}; target the destination job"
                )));
            }
            _ => {
                return Ok(refused(format!(
                    "requeue skipped: job {target} is not in a requeueable state"
                )));
            }
        }
        if job.kind == JobKind::Restart {
            return Ok(refused(format!(
                "requeue skipped: restart job {target} cannot be requeued"
            )));
        }
        let active = jobs.jobs(Some(&job.lane), false).await;
        if let Some(existing) = active.into_iter().find(|candidate| {
            candidate.id != job.id
                && candidate.kind == job.kind
                && candidate.command == job.command
                && candidate.cwd == job.cwd
                && candidate.owner_session == job.owner_session
        }) {
            self.record_ladder_attempt(&keys);
            return Ok(applied(format!(
                "requeue already queued as {} (idempotent)",
                existing.id
            )));
        }
        let reason = if note.trim().is_empty() {
            "observer requeue".to_owned()
        } else {
            format!("observer requeue: {note}")
        };
        let new_job = NewJob {
            kind: job.kind,
            command: job.command.clone(),
            cwd: job.cwd.clone(),
            priority: job.priority,
            owner_session: job.owner_session.clone(),
            notify_session_id: job.notify_session_id.clone(),
            notify_on_finish: job.notify_on_finish,
            prompt: job.prompt.clone(),
            reason: Some(reason),
            label: job.label.clone(),
            tree_rev: job.tree_rev.clone(),
            depends_on: job.depends_on.clone(),
            hold: false,
            schedule: None,
        };
        let queued = match job.metadata.clone() {
            Some(metadata) => {
                jobs.enqueue_with_metadata(job.lane.clone(), new_job, metadata)
                    .await
            }
            None => jobs.enqueue_detailed(job.lane.clone(), new_job).await,
        }
        .map_err(|error| RuntimeError::Task(format!("requeue job {target} failed: {error}")))?;
        self.record_ladder_attempt(&keys);
        Ok(applied(format!(
            "requeued job {target} as {} on lane {}",
            queued.id, job.lane
        )))
    }

    async fn requeue_tool_or_unknown(
        &self,
        target: &str,
        note: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let resolved = self.resolve_repair_target(target).await?;
        let call_id = resolved.as_ref().and_then(|target| target.call_id.clone());
        let session = resolved.as_ref().map(|target| target.session_id.clone());
        let mut found = match session.as_deref() {
            Some(session) => {
                self.failed_tool_in_session(session, call_id.as_deref())
                    .await?
            }
            None => None,
        };
        if found.is_none() {
            found = self.find_failed_tool_call(None, Some(target)).await?;
        }
        let Some(found) = found else {
            return Ok(refused(format!(
                "requeue skipped: no failed tool call found for {target}"
            )));
        };
        let keys = Self::ladder_keys(target, &found.session_id, Some(&found.call_id), &[]);
        if !retryable_tool(&found.tool) {
            let detail = format!(
                "requeue refused: tool call {} ({}) is not idempotent; delivered observer notify to {}",
                found.call_id, found.tool, found.session_id
            );
            let text = format!("[observer notify] {detail}");
            let root = self.session_root(&found.session_id).await?;
            let mut fallback_extra = Map::new();
            fallback_extra.insert("fallback".to_owned(), Value::Bool(true));
            fallback_extra.insert(
                "requeueCallID".to_owned(),
                Value::String(found.call_id.clone()),
            );
            self.deliver_observer_note(
                &found.session_id,
                &root,
                &text,
                Delivery::Steer,
                "notify",
                Some(fallback_extra),
            )
            .await?;
            return Ok(refused(detail));
        }
        let suffix = if note.trim().is_empty() {
            String::new()
        } else {
            format!(" Reason: {}", note.trim())
        };
        let text = format!(
            "[observer requeue] Re-run the idempotent tool call {} ({}) with the same arguments.{suffix}",
            found.call_id, found.tool
        );
        let mut extra = Map::new();
        extra.insert(
            "requeueCallID".to_owned(),
            Value::String(found.call_id.clone()),
        );
        extra.insert("requeueTool".to_owned(), Value::String(found.tool.clone()));
        let root = self.session_root(&found.session_id).await?;
        let staged = self
            .deliver_observer_note(
                &found.session_id,
                &root,
                &text,
                Delivery::Steer,
                "requeue",
                Some(extra),
            )
            .await?;
        self.record_ladder_attempt(&keys);
        if !staged {
            return Ok(applied(format!(
                "requeue already pending for idempotent tool call {} ({}) in {}",
                found.call_id, found.tool, found.session_id
            )));
        }
        Ok(applied(format!(
            "requeued idempotent tool call {} ({}) in {}",
            found.call_id, found.tool, found.session_id
        )))
    }
}

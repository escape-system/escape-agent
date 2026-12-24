//! Opaque job metadata attachment API.

use serde_json::Value;

use crate::error::JobError;
use crate::types::Job;

use super::JobService;

impl JobService {
    /// Attaches or replaces `metadata` on job `id` (following `Merged` targets)
    /// and persists the snapshot (`updated_silent` for already-terminal jobs,
    /// `changed` while active).
    ///
    /// The updated snapshot is persisted by the host event bridge and survives
    /// [`JobService::restore`].
    pub async fn set_metadata(&self, id: &str, metadata: Value) -> Result<Job, JobError> {
        let snapshot = {
            let mut state = self.inner.state.lock().await;
            let current = super::resolve_merged_target(&state, id)?;
            let Some(entry) = state.jobs.get_mut(&current) else {
                return Err(JobError::UnknownJob(current));
            };
            entry.job.metadata = Some(metadata);
            let snapshot = entry.job.clone();
            entry.sender.send_replace(snapshot.clone());
            snapshot
        };
        if snapshot.state.is_terminal() {
            self.inner.events.updated_silent(&snapshot);
        } else {
            self.inner.events.changed(&snapshot);
        }
        Ok(snapshot)
    }
}

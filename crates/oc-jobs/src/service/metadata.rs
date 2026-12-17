//! Opaque job metadata attachment API.

use serde_json::Value;

use crate::error::JobError;
use crate::types::{Job, JobState};

use super::JobService;

impl JobService {
    /// Attaches or replaces `metadata` on job `id` (following `Merged` targets)
    /// and emits a `changed` lifecycle notification.
    ///
    /// The updated snapshot is persisted by the host event bridge and survives
    /// [`JobService::restore`].
    pub async fn set_metadata(&self, id: &str, metadata: Value) -> Result<Job, JobError> {
        let snapshot = {
            let mut state = self.inner.state.lock().await;
            let mut current = id.to_owned();
            for _ in 0..32 {
                match state.jobs.get(&current) {
                    None => return Err(JobError::UnknownJob(current)),
                    Some(entry) => match &entry.job.state {
                        JobState::Merged { target_id } if state.jobs.contains_key(target_id) => {
                            current.clone_from(target_id);
                        }
                        _ => break,
                    },
                }
            }
            let Some(entry) = state.jobs.get_mut(&current) else {
                return Err(JobError::UnknownJob(current));
            };
            entry.job.metadata = Some(metadata);
            let snapshot = entry.job.clone();
            entry.sender.send_replace(snapshot.clone());
            snapshot
        };
        self.inner.events.changed(&snapshot);
        Ok(snapshot)
    }
}

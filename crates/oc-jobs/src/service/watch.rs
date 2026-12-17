//! Job lifecycle watch/subscription API.
//!
//! A [`JobWatch`] yields snapshots of a job across state transitions (`Queued`
//! -> `Running` -> terminal) and transparently follows `Merged { target_id }`
//! into the compound target job.

use std::sync::Arc;

use tokio::sync::watch;

use crate::error::JobError;
use crate::types::{Job, JobState};

use super::{Inner, JobService};

/// Subscription to one conveyor job's state snapshots.
pub struct JobWatch {
    inner: Arc<Inner>,
    receiver: watch::Receiver<Job>,
    current: Job,
}

impl std::fmt::Debug for JobWatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JobWatch")
            .field("id", &self.current.id)
            .field("state", &self.current.state)
            .finish_non_exhaustive()
    }
}

impl JobWatch {
    /// Latest observed snapshot.
    #[must_use]
    pub fn current(&self) -> &Job {
        &self.current
    }

    /// Clones the latest observed snapshot.
    #[must_use]
    pub fn snapshot(&self) -> Job {
        self.current.clone()
    }

    /// Waits for the next job snapshot.
    ///
    /// `Merged { target_id }` transitions are followed into the target job so
    /// callers observe the executing job's `Running`/terminal states. Returns
    /// `None` when the entry disappeared with no newer snapshot.
    pub async fn changed(&mut self) -> Option<Job> {
        if self.receiver.changed().await.is_ok() {
            let job = self.receiver.borrow_and_update().clone();
            if let JobState::Merged { target_id } = &job.state
                && let Some((target, receiver)) = subscribe_existing(&self.inner, target_id).await
            {
                self.current = target.clone();
                self.receiver = receiver;
                return Some(target);
            }
            self.current = job.clone();
            return Some(job);
        }
        let latest = {
            let state = self.inner.state.lock().await;
            state
                .jobs
                .get(&self.current.id)
                .map(|entry| entry.job.clone())
        };
        match latest {
            Some(job) if job.state != self.current.state => {
                self.current = job.clone();
                Some(job)
            }
            _ => None,
        }
    }
}

async fn subscribe_existing(inner: &Arc<Inner>, id: &str) -> Option<(Job, watch::Receiver<Job>)> {
    let state = inner.state.lock().await;
    let mut current_id = id.to_owned();
    for _ in 0..32 {
        let entry = state.jobs.get(&current_id)?;
        match &entry.job.state {
            JobState::Merged { target_id } if state.jobs.contains_key(target_id) => {
                current_id.clone_from(target_id);
            }
            _ => {
                return Some((entry.job.clone(), entry.sender.subscribe()));
            }
        }
    }
    None
}

impl super::Inner {
    pub(super) async fn subscribe_job(
        &self,
        id: &str,
    ) -> Result<(Job, watch::Receiver<Job>), JobError> {
        let state = self.state.lock().await;
        let mut current_id = id.to_owned();
        for _ in 0..32 {
            let entry = state
                .jobs
                .get(&current_id)
                .ok_or_else(|| JobError::UnknownJob(current_id.clone()))?;
            match &entry.job.state {
                JobState::Merged { target_id } if state.jobs.contains_key(target_id) => {
                    current_id.clone_from(target_id);
                }
                _ => return Ok((entry.job.clone(), entry.sender.subscribe())),
            }
        }
        Err(JobError::UnknownJob(id.to_owned()))
    }
}

impl JobService {
    /// Subscribes to state transitions of `id`, following merged targets.
    pub async fn watch(&self, id: &str) -> Result<JobWatch, JobError> {
        let (current, receiver) = self.inner.subscribe_job(id).await?;
        Ok(JobWatch {
            inner: Arc::clone(&self.inner),
            receiver,
            current,
        })
    }
}

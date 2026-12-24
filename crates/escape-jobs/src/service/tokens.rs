//! Shared cancellation-token table keyed by job id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};

use tokio_util::sync::CancellationToken;

use super::JobService;

/// Shared cancellation-token table keyed by job id.
#[derive(Debug, Clone, Default)]
pub struct CancellationTokens {
    inner: Arc<StdMutex<HashMap<String, CancellationToken>>>,
}

impl CancellationTokens {
    /// Returns the token for a live job, if any.
    pub fn get(&self, id: &str) -> Option<CancellationToken> {
        self.lock().get(id).cloned()
    }

    /// Returns whether the job's token has been cancelled.
    pub fn is_cancelled(&self, id: &str) -> bool {
        self.get(id).is_some_and(|token| token.is_cancelled())
    }

    pub(super) fn insert(&self, id: &str, token: CancellationToken) {
        self.lock().insert(id.to_owned(), token);
    }

    pub(super) fn remove(&self, id: &str) {
        self.lock().remove(id);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, CancellationToken>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl JobService {
    /// Looks up the cancellation token for a job still present in memory.
    /// Reads `entry.cancel` directly so callers observe cancellation even after
    /// the job leaves the active token map.
    pub async fn cancellation_token(&self, id: &str) -> Option<CancellationToken> {
        self.inner
            .state
            .lock()
            .await
            .jobs
            .get(id)
            .map(|entry| entry.cancel.clone())
    }
}
